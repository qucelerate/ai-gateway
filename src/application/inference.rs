use crate::domain::{
    identity::{ApiKeyScope, VerifiedIdentity},
    inference::{
        ChatRequest, ChatResponse, ChatStreamEvent, CorrelationId, DeploymentModelReference,
        EmbeddingRequest, EmbeddingResponse, ImageGenerationRequest, ImageGenerationResponse,
        InferenceContext, ProviderAttemptIdempotencyKey,
    },
};
use futures::Stream;
use sha2::{Digest, Sha256};
use std::pin::Pin;
use thiserror::Error;

use super::config_cache::ConfigCache;
use super::{
    AccountedChatRequest, AccountingPolicy, AccountingService, AccountingServiceError,
    accounting::Fallbacks,
    circuit_breaker::{CircuitBreakers, CircuitGuardedAdapter, CircuitPermit},
    provider_resolver::ProviderResolver,
};
use crate::domain::accounting::CatalogProvenance;
#[cfg(test)]
use crate::domain::catalog::ChatInputCountMode;
use crate::persistence::catalog::{CatalogStoreError, ResolvedCatalogRoute, route_from_row};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicOperation {
    Chat,
    ChatStream,
    Embeddings,
    /// A line of a chat batch (D-021).
    ChatBatch,
    /// A line of an embeddings batch.
    EmbeddingsBatch,
    /// Images from a prompt (D-037), served with an inference key.
    ImageGeneration,
    /// Text from audio (D-038), served with an inference key.
    Transcription,
    /// Audio from text (D-038), served with an inference key.
    Speech,
    /// A realtime voice session (D-039), served with an inference key.
    Realtime,
}

impl PublicOperation {
    fn capability(self) -> ApiKeyScope {
        match self {
            Self::Chat
            | Self::ChatStream
            | Self::ChatBatch
            | Self::ImageGeneration
            | Self::Transcription
            | Self::Speech
            | Self::Realtime => ApiKeyScope::Inference,
            Self::Embeddings | Self::EmbeddingsBatch => ApiKeyScope::Embeddings,
        }
    }

    /// The operation a catalog route serves, by its catalog name.
    fn from_catalog(operation: &str) -> Option<Self> {
        Some(match operation {
            "chat" => Self::Chat,
            "chat_stream" => Self::ChatStream,
            "embeddings" => Self::Embeddings,
            "chat_batch" => Self::ChatBatch,
            "embeddings_batch" => Self::EmbeddingsBatch,
            "image_generation" => Self::ImageGeneration,
            "transcription" => Self::Transcription,
            "speech" => Self::Speech,
            "realtime" => Self::Realtime,
            _ => return None,
        })
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::ChatStream => "chat_stream",
            Self::Embeddings => "embeddings",
            Self::ChatBatch => "chat_batch",
            Self::EmbeddingsBatch => "embeddings_batch",
            Self::ImageGeneration => "image_generation",
            Self::Transcription => "transcription",
            Self::Speech => "speech",
            Self::Realtime => "realtime",
        }
    }
}

/// An alias in a model listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedModel {
    pub name: String,
    /// Catalog operation names, sorted.
    pub operations: Vec<&'static str>,
    /// The chat route's output cap, where the alias serves chat.
    pub max_output_tokens: Option<u32>,
}

#[derive(Clone)]
pub struct PublicModelAlias {
    pub name: String,
    pub operation: PublicOperation,
    pub capability: ApiKeyScope,
    pub deployment: String,
    pub model: String,
    pub adapter_instance_key: Option<String>,
    pub provider_family: Option<String>,
    /// Whether every deployment the route may reach takes tools (D-032).
    pub tools: bool,
    /// Whether every deployment the route may reach takes images (D-036).
    pub images: bool,
    /// Whether every deployment the route may reach takes structured
    /// output (D-040).
    pub structured_output: bool,
    /// The reasoning efforts every deployment the route may reach takes
    /// (D-041).
    pub reasoning_efforts: Vec<crate::domain::inference::ReasoningEffort>,
    /// The sizes and qualities every deployment the route may reach takes
    /// (D-037); empty for other operations.
    pub image_options: Vec<crate::domain::catalog::ImageOption>,
    /// This deployment's per-image prices (D-037); empty where it is priced
    /// by tokens.
    pub image_prices: Vec<crate::domain::catalog::ImagePrice>,
    /// Whether every deployment the route may reach takes audio in chat
    /// (D-038).
    pub audio_input: bool,
    /// A realtime route's session limits (D-039); the defaults elsewhere.
    pub realtime: crate::domain::catalog::RealtimeLimits,
    /// Whether the deployments the route may reach make tool call ids of
    /// different dialects (D-032), so no conversation with calls can be
    /// replayed to every one of them.
    pub mixed_tool_call_ids: bool,
    /// The tool options a deployment the route may reach refuses (D-032).
    pub tool_option_refusals: crate::domain::catalog::ToolOptionRefusals,
    policy: AccountingPolicy,
}

#[derive(Clone)]
pub struct PublicModelCatalog {
    aliases: Vec<PublicModelAlias>,
}

impl PublicModelCatalog {
    #[cfg(test)]
    pub(crate) fn for_tests(policy: AccountingPolicy) -> Self {
        let chat_policy = policy.clone().with_route("deployment", "model");
        let embedding_policy = policy.with_route("embedding-deployment", "embedding-model");
        Self {
            aliases: vec![
                PublicModelAlias {
                    name: "chat-default".into(),
                    operation: PublicOperation::Chat,
                    capability: ApiKeyScope::Inference,
                    deployment: "deployment".into(),
                    model: "model".into(),
                    adapter_instance_key: None,
                    provider_family: None,
                    tools: true,
                    images: true,
                    structured_output: true,
                    reasoning_efforts: crate::domain::inference::ReasoningEffort::ALL.to_vec(),
                    image_options: Vec::new(),
                    image_prices: Vec::new(),
                    audio_input: true,
                    realtime: Default::default(),
                    mixed_tool_call_ids: false,
                    tool_option_refusals: Default::default(),
                    policy: chat_policy,
                },
                PublicModelAlias {
                    name: "chat-default".into(),
                    operation: PublicOperation::ChatStream,
                    capability: ApiKeyScope::Inference,
                    deployment: "deployment".into(),
                    model: "model".into(),
                    adapter_instance_key: None,
                    provider_family: None,
                    tools: true,
                    images: true,
                    structured_output: true,
                    reasoning_efforts: crate::domain::inference::ReasoningEffort::ALL.to_vec(),
                    image_options: Vec::new(),
                    image_prices: Vec::new(),
                    audio_input: true,
                    realtime: Default::default(),
                    mixed_tool_call_ids: false,
                    tool_option_refusals: Default::default(),
                    policy: AccountingPolicy::for_tests().with_route("deployment", "model"),
                },
                PublicModelAlias {
                    name: "embedding-default".into(),
                    operation: PublicOperation::Embeddings,
                    capability: ApiKeyScope::Embeddings,
                    deployment: "embedding-deployment".into(),
                    model: "embedding-model".into(),
                    adapter_instance_key: None,
                    provider_family: None,
                    tools: true,
                    images: true,
                    structured_output: true,
                    reasoning_efforts: crate::domain::inference::ReasoningEffort::ALL.to_vec(),
                    image_options: Vec::new(),
                    image_prices: Vec::new(),
                    audio_input: true,
                    realtime: Default::default(),
                    mixed_tool_call_ids: false,
                    tool_option_refusals: Default::default(),
                    policy: embedding_policy.clone(),
                },
                PublicModelAlias {
                    name: "chat-default".into(),
                    operation: PublicOperation::ChatBatch,
                    capability: ApiKeyScope::Inference,
                    deployment: "deployment".into(),
                    model: "model".into(),
                    adapter_instance_key: Some("openai-primary".into()),
                    provider_family: Some("openai".into()),
                    tools: true,
                    images: true,
                    structured_output: true,
                    reasoning_efforts: crate::domain::inference::ReasoningEffort::ALL.to_vec(),
                    image_options: Vec::new(),
                    image_prices: Vec::new(),
                    audio_input: true,
                    realtime: Default::default(),
                    mixed_tool_call_ids: false,
                    tool_option_refusals: Default::default(),
                    policy: AccountingPolicy::for_tests()
                        .with_route("deployment", "model")
                        .with_chat_input_count_mode(ChatInputCountMode::Unsupported),
                },
                PublicModelAlias {
                    name: "embedding-default".into(),
                    operation: PublicOperation::EmbeddingsBatch,
                    capability: ApiKeyScope::Embeddings,
                    deployment: "embedding-deployment".into(),
                    model: "embedding-model".into(),
                    adapter_instance_key: Some("openai-primary".into()),
                    provider_family: Some("openai".into()),
                    tools: true,
                    images: true,
                    structured_output: true,
                    reasoning_efforts: crate::domain::inference::ReasoningEffort::ALL.to_vec(),
                    image_options: Vec::new(),
                    image_prices: Vec::new(),
                    audio_input: true,
                    realtime: Default::default(),
                    mixed_tool_call_ids: false,
                    tool_option_refusals: Default::default(),
                    policy: embedding_policy,
                },
            ],
        }
    }

    pub(crate) fn resolve(
        &self,
        name: &str,
        operation: PublicOperation,
    ) -> Option<&PublicModelAlias> {
        self.aliases.iter().find(|alias| {
            alias.name == name
                && alias.operation == operation
                && alias.capability == operation.capability()
        })
    }

    fn from_route(
        route: ResolvedCatalogRoute,
        base: &AccountingPolicy,
    ) -> Result<PublicModelAlias, InferenceFacadeError> {
        let operation = PublicOperation::from_catalog(&route.operation)
            .ok_or(InferenceFacadeError::UnknownModel)?;
        let capability = operation.capability();
        let count_mode = route.chat_input_count_mode;
        let policy = base.clone().with_catalog(
            route.deployment.clone(),
            route.model.clone(),
            route.price.clone(),
            route.currency.clone(),
            CatalogProvenance {
                release_id: route.release_id,
                route_id: route.route_id,
                deployment_id: route.deployment_id,
                price_id: route.price_id,
                digest: route.digest.0,
                operation: route.operation.clone(),
                family: route.family.clone(),
                price_source: route.source.clone(),
                price_override_id: route.price_override_id,
                chat_input_count_mode: count_mode.as_str().to_owned(),
            },
        );
        let policy = policy
            .with_capability_policy(
                usize::try_from(route.max_input_bytes)
                    .map_err(|_| InferenceFacadeError::UnknownModel)?,
                std::num::NonZeroU32::new(route.max_output_tokens)
                    .ok_or(InferenceFacadeError::UnknownModel)?,
                std::num::NonZeroU32::new(route.max_tokens_per_byte)
                    .ok_or(InferenceFacadeError::UnknownModel)?,
                &route.tokenizer,
                std::time::Duration::from_secs(route.reservation_ttl_seconds),
            )
            .with_reasoning_allowance(route.reasoning_allowance_tokens);
        Ok(PublicModelAlias {
            name: String::new(),
            operation,
            capability,
            deployment: route.deployment,
            model: route.model,
            adapter_instance_key: Some(route.adapter_instance_key),
            provider_family: Some(route.family),
            tools: route.tools,
            images: route.images,
            structured_output: route.structured_output,
            reasoning_efforts: route.reasoning_efforts,
            image_options: route.image_options,
            image_prices: route.image_prices,
            audio_input: route.audio_input,
            realtime: route.realtime,
            mixed_tool_call_ids: route.mixed_tool_call_ids,
            tool_option_refusals: route.tool_option_refusals,
            policy,
        })
    }
}

#[derive(Debug, Error)]
pub enum InferenceFacadeError {
    #[error("unknown or incompatible public model alias")]
    UnknownModel,
    #[error("identity lacks the capability bound to the public alias")]
    InsufficientScope,
    #[error(transparent)]
    Catalog(#[from] CatalogStoreError),
    #[error(transparent)]
    Accounting(#[from] AccountingServiceError),
    #[error("the deployment's circuit is open")]
    CircuitOpen { retry_after_seconds: u32 },
    /// The alias routes only to deployments the organization's routing
    /// policy does not permit (D-023).
    #[error("the organization's routing policy permits none of the alias's deployments")]
    RoutingPolicyDenied,
    /// Every deployment the alias may reach serves a model the organization
    /// restricted (D-052).
    #[error("the organization restricted the model of every deployment the alias may reach")]
    ModelRestricted,
    /// The identity's model access lists do not permit the alias (D-056).
    /// Carries the alias as the request named it, never the lists.
    #[error("the identity may not call model alias {0}")]
    ModelNotPermitted(String),
    /// The request uses tools and the alias's route does not take them, or
    /// its provider cannot honour a tool option the request sets (D-032).
    #[error("{0}")]
    ToolsUnsupported(&'static str),
    /// A message carries an image and the alias's route does not take
    /// images (D-036).
    #[error("this model alias does not take images")]
    ImagesUnsupported,
    /// The request asks for structured output and the alias's route does
    /// not take it (D-040).
    #[error("this model alias does not take structured output")]
    StructuredOutputUnsupported,
    /// The request asks for a reasoning effort that not every deployment
    /// of the alias's route takes (D-041).
    #[error("this model alias does not take this reasoning effort")]
    ReasoningEffortUnsupported,
    /// No size and quality the alias's route takes matches the image
    /// generation request's, on every deployment it may reach (D-037).
    #[error("this model alias does not generate images of the size and quality asked for")]
    ImageOptionsUnsupported,
    /// A message carries an audio clip and the alias's route does not take
    /// audio (D-038).
    #[error("this model alias does not take audio")]
    AudioInputUnsupported,
    /// A deployment the alias's route may reach cannot take a sampling
    /// option the request sets (D-057); the text says which and why.
    #[error("{0}")]
    SamplingUnsupported(&'static str),
    /// A deployment the alias's route may reach cannot serve the
    /// transcription or speech request as asked (D-038); the text says why.
    #[error("{0}")]
    AudioOptionsUnsupported(&'static str),
}

/// Refuses a request the alias cannot serve as asked: images or audio where
/// its route does not take them (D-036, D-038), and tools as
/// [`check_tools`] does.
/// Called before anything is reserved.
pub(crate) fn check_capabilities(
    alias: &PublicModelAlias,
    request: &ChatRequest,
) -> Result<(), InferenceFacadeError> {
    if request.uses_images() && !alias.images {
        return Err(InferenceFacadeError::ImagesUnsupported);
    }
    if request.uses_audio() && !alias.audio_input {
        return Err(InferenceFacadeError::AudioInputUnsupported);
    }
    if request.uses_structured_output() && !alias.structured_output {
        return Err(InferenceFacadeError::StructuredOutputUnsupported);
    }
    if let Some(effort) = request.reasoning_effort
        && !alias.reasoning_efforts.contains(&effort)
    {
        return Err(InferenceFacadeError::ReasoningEffortUnsupported);
    }
    if let Some(refusal) = option_refusals(alias).sampling_refusal(request) {
        return Err(InferenceFacadeError::SamplingUnsupported(refusal));
    }
    check_tools(alias, request)
}

/// The tool and sampling options some deployment `alias`'s route may reach
/// refuses (D-032, D-057), by the wire each is called through (a partner
/// model on an Agent Platform account goes over its publisher's API, not
/// Gemini's), so a failover never meets a refusal after the request was
/// reserved. The primary's own wire is checked too, for a route resolved
/// without the catalog's.
fn option_refusals(alias: &PublicModelAlias) -> crate::domain::catalog::ToolOptionRefusals {
    let own = alias
        .provider_family
        .as_deref()
        .map(|family| crate::domain::catalog::ToolOptionRefusals::of(family, &alias.model))
        .unwrap_or_default();
    alias.tool_option_refusals.or(own)
}

/// Why a request with tools is refused by an alias whose deployments are
/// not all set to take them (D-032), and where an administrator sets it
/// (Phase 20): self-hosted and other OpenAI-compatible deployments start
/// without it.
pub(crate) const TOOLS_NOT_SET_DETAIL: &str = "this model alias does not take tools: not every deployment it routes to is set to take them. An organization administrator turns on Tool calling for each of them in the admin console (Providers & catalog, Edit on the deployment) or through the admin catalog API (the chat capability's tools), which publishes a new catalog release";

/// Refuses a request that uses tools where `alias` cannot serve them as
/// asked (D-032), before anything is reserved.
pub(crate) fn check_tools(
    alias: &PublicModelAlias,
    request: &ChatRequest,
) -> Result<(), InferenceFacadeError> {
    if !request.uses_tools() {
        return Ok(());
    }
    if !alias.tools {
        return Err(InferenceFacadeError::ToolsUnsupported(TOOLS_NOT_SET_DETAIL));
    }
    if alias.mixed_tool_call_ids {
        return Err(InferenceFacadeError::ToolsUnsupported(
            "this model alias routes to deployments whose tool call ids differ (Gemini's and other providers'), so a conversation's calls cannot be sent back to any of them: for tool calling, an alias's deployments must share a provider family",
        ));
    }
    if let Some(refusal) = option_refusals(alias).refusal(request) {
        return Err(InferenceFacadeError::ToolsUnsupported(refusal));
    }
    Ok(())
}

/// What a hit shows in the response and its trace (D-045).
fn hit_view(hit: &super::semantic_cache::CacheHit) -> crate::domain::semantic_cache::CacheHitView {
    crate::domain::semantic_cache::CacheHitView {
        matched: hit.matched,
        similarity: hit.similarity,
        entry_id: hit.entry_id,
        original_usage: hit.answer.original_usage,
    }
}

/// What the cache made of a chat request.
enum Cached {
    /// Answered, and settled at zero.
    Hit(Box<ChatResponse>, super::semantic_cache::CacheHit),
    /// Not answered: how its answer is stored (when the alias is cached)
    /// and its embedding (when one was made).
    Miss(Option<super::semantic_cache::CachePlan>, Option<Vec<f32>>),
}

/// A streamed miss's answer, offered to the cache once it completes.
struct PendingStore {
    cache: super::semantic_cache::SemanticCache,
    identity: VerifiedIdentity,
    plan: super::semantic_cache::CachePlan,
    vector: Option<Vec<f32>>,
    request_id: uuid::Uuid,
}

/// Passes a streamed miss through unchanged, assembling its answer; on the
/// completing event it offers the answer to the cache (D-045). A stream
/// that fails, or is dropped first, offers nothing.
struct StoringStream {
    inner: AccountedEventStream,
    assembler: Option<crate::domain::semantic_cache::AnswerAssembler>,
    store: Option<PendingStore>,
}

impl Stream for StoringStream {
    type Item = Result<ChatStreamEvent, crate::domain::inference::ProviderError>;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let item = self.inner.as_mut().poll_next(cx);
        match &item {
            std::task::Poll::Ready(Some(Ok(event))) => {
                if let Some(assembler) = self.assembler.as_mut() {
                    assembler.push(event);
                }
                if matches!(event, ChatStreamEvent::ResponseCompleted(_)) {
                    let assembled = self
                        .assembler
                        .take()
                        .and_then(|assembler| assembler.finish());
                    if let (Some((choices, usage)), Some(pending)) = (assembled, self.store.take())
                    {
                        pending.cache.store(
                            &pending.identity,
                            pending.plan,
                            pending.vector,
                            choices,
                            usage,
                            pending.request_id,
                        );
                    }
                }
            }
            std::task::Poll::Ready(Some(Err(_))) => {
                self.assembler = None;
                self.store = None;
            }
            _ => {}
        }
        item
    }
}

pub type AccountedEventStream = Pin<
    Box<dyn Stream<Item = Result<ChatStreamEvent, crate::domain::inference::ProviderError>> + Send>,
>;

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        result.push(HEX[(byte >> 4) as usize] as char);
        result.push(HEX[(byte & 0x0f) as usize] as char);
    }
    result
}

fn frame_digest(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_be_bytes());
    digest.update(bytes);
}

fn provider_attempt_idempotency_key(
    identity: &VerifiedIdentity,
    alias: &PublicModelAlias,
    idempotency_key: &str,
) -> Result<ProviderAttemptIdempotencyKey, InferenceFacadeError> {
    let mut digest = Sha256::new();
    frame_digest(
        &mut digest,
        b"qucelerate-gateway/provider-attempt-idempotency/v1",
    );
    frame_digest(&mut digest, identity.organization_id.0.as_bytes());
    frame_digest(&mut digest, identity.service_account_id.0.as_bytes());
    frame_digest(
        &mut digest,
        alias
            .adapter_instance_key
            .as_deref()
            .unwrap_or("-")
            .as_bytes(),
    );
    frame_digest(&mut digest, idempotency_key.as_bytes());
    ProviderAttemptIdempotencyKey::new(format!(
        "gw-provider-attempt-{}",
        hex_encode(&digest.finalize())
    ))
    .map_err(|_| InferenceFacadeError::UnknownModel)
}

/// A request's route: the deployment it goes to first, those it may fail
/// over to, and the key of the attempt a retry replays.
pub(super) struct Resolved {
    pub(super) alias: PublicModelAlias,
    fallbacks: Vec<PublicModelAlias>,
    attempt_key: Option<String>,
}

/// A request admitted to its first deployment.
pub(super) struct Admitted {
    pub(super) accounting: AccountingService,
    pub(super) context: InferenceContext,
    fallbacks: Option<Box<dyn Fallbacks>>,
    accounted: AccountedChatRequest,
}

/// The rest of a request's route, each admitted (its circuit closed) only
/// when the request fails over to it.
struct RouteFallbacks {
    facade: InferenceFacade,
    identity: VerifiedIdentity,
    correlation_id: CorrelationId,
    idempotency_key: String,
    rest: std::collections::VecDeque<PublicModelAlias>,
}

#[async_trait::async_trait]
impl Fallbacks for RouteFallbacks {
    async fn next(&mut self) -> Option<(AccountingService, InferenceContext)> {
        while let Some(alias) = self.rest.pop_front() {
            let Ok(context) = InferenceFacade::context(
                &self.identity,
                &alias,
                self.correlation_id,
                &self.idempotency_key,
            ) else {
                continue;
            };
            if !self.identity.scopes.contains(&alias.capability) {
                continue;
            }
            if let Ok(accounting) = self
                .facade
                .accounting_for(&self.identity, &alias, &context)
                .await
            {
                return Some((accounting, context));
            }
        }
        None
    }
}

#[derive(Clone)]
pub struct InferenceFacade {
    accounting: AccountingService,
    catalog: PublicModelCatalog,
    config: Option<ConfigCache>,
    providers: Option<ProviderResolver>,
    breakers: CircuitBreakers,
    evidence: super::model_evidence::EvidenceRecorder,
    route_evidence: super::routing::RouteEvidence,
    /// The response cache (D-045); none caches nothing.
    cache: Option<super::semantic_cache::SemanticCache>,
}

/// What the cache did for a chat request (D-045).
#[derive(Clone, Debug, PartialEq)]
pub enum CacheStatus {
    /// The alias is not cached, or the request cannot be.
    Off,
    /// Not found: the provider answered, and the answer is offered to the
    /// cache.
    Miss,
    /// Answered from the cache.
    Hit(crate::domain::semantic_cache::CacheHitView),
}

impl InferenceFacade {
    #[cfg(test)]
    pub(crate) fn new(accounting: AccountingService) -> Self {
        let catalog = PublicModelCatalog::for_tests(accounting.policy());
        Self {
            accounting,
            catalog,
            config: None,
            providers: None,
            breakers: CircuitBreakers::default(),
            evidence: super::model_evidence::EvidenceRecorder::disabled(),
            route_evidence: super::routing::RouteEvidence::default(),
            cache: None,
        }
    }

    /// Serves no models: every alias is unknown. For states that never
    /// run inference.
    pub(crate) fn without_models(accounting: AccountingService) -> Self {
        Self {
            accounting,
            catalog: PublicModelCatalog {
                aliases: Vec::new(),
            },
            config: None,
            providers: None,
            breakers: CircuitBreakers::default(),
            evidence: super::model_evidence::EvidenceRecorder::disabled(),
            route_evidence: super::routing::RouteEvidence::default(),
            cache: None,
        }
    }

    /// Routes from `config`, the configuration versions this process has
    /// loaded.
    pub(crate) fn from_config(
        accounting: AccountingService,
        config: ConfigCache,
        providers: ProviderResolver,
    ) -> Self {
        Self {
            accounting,
            catalog: PublicModelCatalog {
                aliases: Vec::new(),
            },
            config: Some(config),
            providers: Some(providers),
            breakers: CircuitBreakers::default(),
            evidence: super::model_evidence::EvidenceRecorder::disabled(),
            route_evidence: super::routing::RouteEvidence::default(),
            cache: None,
        }
    }

    /// Accounting bound to the alias policy and to the adapter that serves
    /// the request: the organization's stored credential for the routed key
    /// when it has one, otherwise the process adapter. Attempts that did
    /// nothing are retried (`provider_retry`); the adapter reports its final
    /// outcome to the deployment's circuit, which must have admitted the
    /// request first, so a request refused by an open circuit fails before
    /// credentials are loaded or anything is reserved.
    /// Records what this facade's traffic shows about model availability.
    pub(crate) fn with_evidence(
        mut self,
        evidence: super::model_evidence::EvidenceRecorder,
    ) -> Self {
        self.evidence = evidence;
        self
    }

    /// Answers cached aliases' chat from `cache` (D-045).
    pub(crate) fn with_cache(mut self, cache: super::semantic_cache::SemanticCache) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Skips deployments whose stored availability evidence says the
    /// organization cannot call them, where a route has another (D-023).
    pub(crate) fn with_route_evidence(mut self, evidence: super::routing::RouteEvidence) -> Self {
        self.route_evidence = evidence;
        self
    }

    /// The adapter that serves this organization on `context`'s route: its
    /// own (stored credentials), else the process's. Holds no circuit permit.
    async fn organization_adapter(
        &self,
        identity: &VerifiedIdentity,
        accounting: &AccountingService,
        context: &InferenceContext,
    ) -> Result<std::sync::Arc<dyn crate::provider::InferenceProviderAdapter>, InferenceFacadeError>
    {
        Ok(match &self.providers {
            Some(providers) => providers
                .resolve(identity.organization_id, context)
                .await
                .map_err(AccountingServiceError::from)?,
            None => None,
        }
        .unwrap_or_else(|| accounting.provider()))
    }

    async fn accounting_for(
        &self,
        identity: &VerifiedIdentity,
        alias: &PublicModelAlias,
        context: &InferenceContext,
    ) -> Result<AccountingService, InferenceFacadeError> {
        let permit: CircuitPermit = self
            .breakers
            .admit(identity.organization_id, context)
            .map_err(|open| InferenceFacadeError::CircuitOpen {
                retry_after_seconds: open.retry_after_seconds,
            })?;
        let accounting = self.accounting.with_policy(alias.policy.clone());
        let adapter = self
            .organization_adapter(identity, &accounting, context)
            .await?;
        // Evidence sees each call's final outcome, after retries.
        let reporting = super::model_evidence::EvidenceReportingAdapter::new(
            std::sync::Arc::new(super::provider_retry::RetryingAdapter::new(adapter)),
            self.evidence.clone(),
            identity.organization_id,
        );
        Ok(
            accounting.with_provider(std::sync::Arc::new(CircuitGuardedAdapter::new(
                std::sync::Arc::new(reporting),
                permit,
            ))),
        )
    }

    /// The route `name` and `operation` take for this request, and the
    /// deployments it may fail over to. Where the alias routes to several
    /// deployments, a retry under an `idempotency_key` already reserved
    /// replays the request's latest attempt (its own, or the failover that
    /// replaced it): it goes to the deployment that attempt named, whatever
    /// its health is now, under that attempt's key, so it replays rather
    /// than conflicting. Every attempt of a route that may fail over is held
    /// at the highest price of the deployments it may reach (D-023).
    pub(super) async fn resolve(
        &self,
        identity: &VerifiedIdentity,
        name: &str,
        operation: PublicOperation,
        idempotency_key: Option<&str>,
    ) -> Result<Resolved, InferenceFacadeError> {
        // Before the catalog is read, so an alias outside the identity's
        // lists is refused alike whether or not it exists, and before
        // anything is reserved (D-056).
        if !identity.model_access.permits(name) {
            return Err(InferenceFacadeError::ModelNotPermitted(name.to_owned()));
        }
        let Some(config) = &self.config else {
            return Ok(Resolved {
                alias: self
                    .catalog
                    .resolve(name, operation)
                    .cloned()
                    .ok_or(InferenceFacadeError::UnknownModel)?,
                fallbacks: Vec::new(),
                attempt_key: idempotency_key.map(str::to_owned),
            });
        };
        let configured = config
            .routes_or_refresh(identity.organization_id, name, operation.as_str())
            .await;
        // Whether the alias may fail over is the configured route's, not
        // what the routing policy and model statuses leave of it: a request
        // that failed over before either changed still replays its latest
        // attempt.
        let several = configured.len() > 1;
        let forbidden: Vec<uuid::Uuid> = configured
            .iter()
            .filter(|candidate| !candidate.permitted)
            .map(|candidate| candidate.row.route_id)
            .collect();
        let restricted: Vec<uuid::Uuid> = configured
            .iter()
            .filter(|candidate| candidate.restricted)
            .map(|candidate| candidate.row.route_id)
            .collect();
        let candidates =
            super::routing::permitted(configured).map_err(|refusal| match refusal {
                super::routing::Refusal::Policy => InferenceFacadeError::RoutingPolicyDenied,
                super::routing::Refusal::Restricted => InferenceFacadeError::ModelRestricted,
            })?;
        let latest = match idempotency_key {
            Some(key) if several => self
                .accounting
                .store()
                .latest_attempt_by_service_account_idempotency(
                    identity.organization_id,
                    identity.service_account_id,
                    key,
                )
                .await
                .map_err(AccountingServiceError::from)?,
            _ => None,
        };
        // A retry whose latest attempt went to a deployment the policy now
        // forbids, or whose model is now restricted (D-052), is refused:
        // replaying it elsewhere under that attempt's key would be a
        // different request.
        let latest_route = latest
            .as_ref()
            .and_then(|reservation| reservation.catalog_provenance.as_ref())
            .map(|provenance| provenance.route_id);
        if latest_route.is_some_and(|route| forbidden.contains(&route)) {
            return Err(InferenceFacadeError::RoutingPolicyDenied);
        }
        if latest_route.is_some_and(|route| restricted.contains(&route)) {
            return Err(InferenceFacadeError::ModelRestricted);
        }
        let selection = super::routing::select(
            identity.organization_id,
            candidates,
            latest
                .as_ref()
                .and_then(|reservation| reservation.catalog_provenance.as_ref())
                .map(|provenance| provenance.route_id),
            super::routing::roll(
                identity.organization_id,
                identity.service_account_id.0,
                idempotency_key,
            ),
            &self.breakers,
            &self.route_evidence,
        )
        .await
        .ok_or(InferenceFacadeError::UnknownModel)?;
        let first = route_from_row(selection.row)?;
        let fallbacks = selection
            .fallbacks
            .into_iter()
            .map(route_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        let hold_price = if fallbacks.is_empty() {
            None
        } else {
            crate::domain::accounting::PriceSnapshot::ceiling(
                std::iter::once(&first)
                    .chain(&fallbacks)
                    .map(|route| &route.price),
            )
        };
        let base = self.accounting.policy();
        let alias = |route: ResolvedCatalogRoute| {
            let mut alias = PublicModelCatalog::from_route(route, &base)?;
            alias.policy = alias.policy.with_hold_price(hold_price.clone());
            Ok::<_, InferenceFacadeError>(alias)
        };
        Ok(Resolved {
            alias: alias(first)?,
            fallbacks: fallbacks.into_iter().map(alias).collect::<Result<_, _>>()?,
            attempt_key: latest
                .map(|reservation| reservation.idempotency_key)
                .or_else(|| idempotency_key.map(str::to_owned)),
        })
    }

    /// Accounting for the first of `resolved`'s deployments whose circuit
    /// admits the request, the rest left to fail over to.
    pub(super) async fn admitted(
        &self,
        identity: &VerifiedIdentity,
        resolved: Resolved,
        correlation_id: CorrelationId,
        idempotency_key: &str,
    ) -> Result<Admitted, InferenceFacadeError> {
        if !identity.scopes.contains(&resolved.alias.capability) {
            return Err(InferenceFacadeError::InsufficientScope);
        }
        let mut rest = std::collections::VecDeque::from(resolved.fallbacks);
        let mut alias = resolved.alias;
        loop {
            let context = Self::context(identity, &alias, correlation_id, idempotency_key)?;
            match self.accounting_for(identity, &alias, &context).await {
                Ok(accounting) => {
                    let fallbacks: Option<Box<dyn Fallbacks>> = (!rest.is_empty()).then(|| {
                        Box::new(RouteFallbacks {
                            facade: self.clone(),
                            identity: identity.clone(),
                            correlation_id,
                            idempotency_key: idempotency_key.to_owned(),
                            rest,
                        }) as Box<dyn Fallbacks>
                    });
                    return Ok(Admitted {
                        accounting,
                        context,
                        fallbacks,
                        accounted: AccountedChatRequest::new(
                            resolved
                                .attempt_key
                                .unwrap_or_else(|| idempotency_key.to_owned()),
                        ),
                    });
                }
                Err(error @ InferenceFacadeError::CircuitOpen { .. }) => {
                    let Some(next) = rest.pop_front() else {
                        return Err(error);
                    };
                    crate::metrics::global().inc(
                        &crate::metrics::ROUTE_FAILOVERS,
                        &[
                            crate::metrics::provider_family_label(alias.provider_family.as_deref()),
                            "circuit_open",
                        ],
                    );
                    alias = next;
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn context(
        identity: &VerifiedIdentity,
        alias: &PublicModelAlias,
        correlation_id: CorrelationId,
        idempotency_key: &str,
    ) -> Result<InferenceContext, InferenceFacadeError> {
        let attempt = provider_attempt_idempotency_key(identity, alias, idempotency_key)?;
        let context = InferenceContext::new(
            correlation_id,
            attempt,
            DeploymentModelReference::new(alias.deployment.clone(), alias.model.clone())
                .map_err(|_| InferenceFacadeError::UnknownModel)?,
        );
        Ok(
            match (&alias.adapter_instance_key, &alias.provider_family) {
                (Some(key), Some(family)) => context
                    .with_adapter_instance_key(key.clone())
                    .with_provider_family(family.clone()),
                (Some(key), None) => context.with_adapter_instance_key(key.clone()),
                _ => context,
            },
        )
    }

    /// The route and accounting policy of a batch line's alias, checked
    /// against the identity's capabilities as a single request would be.
    pub(crate) async fn resolve_batch(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        operation: PublicOperation,
    ) -> Result<PublicModelAlias, InferenceFacadeError> {
        let alias = self.resolve(identity, alias, operation, None).await?.alias;
        if !identity.scopes.contains(&alias.capability) {
            return Err(InferenceFacadeError::InsufficientScope);
        }
        Ok(alias)
    }

    /// The adapter a batch line run as a single request (emulated) goes
    /// to through `alias`, to check each line as a single request is
    /// checked before it is reserved.
    pub(crate) async fn batch_line_check(
        &self,
        identity: &VerifiedIdentity,
        alias: &PublicModelAlias,
    ) -> Result<BatchLineCheck, InferenceFacadeError> {
        let context = Self::context(identity, alias, CorrelationId::new(), "batch-line-check")?;
        let adapter = match &self.providers {
            Some(providers) => providers
                .resolve(identity.organization_id, &context)
                .await
                .map_err(AccountingServiceError::from)?,
            None => None,
        }
        .unwrap_or_else(|| self.accounting.provider());
        Ok(BatchLineCheck { context, adapter })
    }

    /// The reservation of one batch line on `alias` (from
    /// [`Self::resolve_batch`]), held for `ttl`.
    pub(crate) fn plan_batch_line(
        &self,
        identity: &VerifiedIdentity,
        alias: &PublicModelAlias,
        request: &crate::domain::batch::LineRequest,
        idempotency_key: &str,
        ttl: std::time::Duration,
    ) -> Result<crate::persistence::accounting::ReservationRequest, InferenceFacadeError> {
        let context = Self::context(identity, alias, CorrelationId::new(), idempotency_key)?;
        Ok(self
            .accounting
            .with_policy(alias.policy.clone())
            .plan_batch_line(identity, &context, request, idempotency_key, ttl)?)
    }

    pub async fn chat(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        request: ChatRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
    ) -> Result<ChatResponse, InferenceFacadeError> {
        self.chat_cached(
            identity,
            alias,
            request,
            idempotency_key,
            correlation_id,
            false,
        )
        .await
        .map(|(response, _)| response)
    }

    /// Chat, answered from the response cache where the organization caches
    /// `alias` and `use_cache` (the client did not send `Gateway-Cache:
    /// off`) allows (D-045).
    pub async fn chat_cached(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        request: ChatRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
        use_cache: bool,
    ) -> Result<(ChatResponse, CacheStatus), InferenceFacadeError> {
        let resolved = self
            .resolve(
                identity,
                alias,
                PublicOperation::Chat,
                Some(idempotency_key),
            )
            .await?;
        check_capabilities(&resolved.alias, &request)?;
        for fallback in &resolved.fallbacks {
            check_capabilities(fallback, &request)?;
        }
        let (plan, vector) = match self
            .answer_from_cache(
                identity,
                alias,
                &resolved,
                &request,
                idempotency_key,
                correlation_id,
                use_cache,
            )
            .await?
        {
            Cached::Hit(response, hit) => {
                return Ok((*response, CacheStatus::Hit(hit_view(&hit))));
            }
            Cached::Miss(plan, vector) => (plan, vector),
        };
        let admitted = self
            .admitted(identity, resolved, correlation_id, idempotency_key)
            .await?;
        admitted
            .accounting
            .preflight(&admitted.context, Some(&request))?;
        let response = admitted
            .accounting
            .chat_routed(
                identity,
                admitted.context,
                request,
                admitted.accounted,
                admitted.fallbacks,
            )
            .await?;
        match (plan, &self.cache) {
            (Some(plan), Some(cache)) => {
                cache.store(
                    identity,
                    plan,
                    vector,
                    response.choices().to_vec(),
                    crate::domain::semantic_cache::OriginalUsage::of(
                        response.usage().map(|usage| usage.usage()).as_ref(),
                    ),
                    correlation_id.0,
                );
                Ok((response, CacheStatus::Miss))
            }
            _ => Ok((response, CacheStatus::Off)),
        }
    }

    /// Answers a chat request from the cache when it can (a hit, admitted
    /// and settled at zero); otherwise how it is stored once answered, and
    /// its embedding, when one was made.
    #[allow(clippy::too_many_arguments)]
    async fn answer_from_cache(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        resolved: &Resolved,
        request: &ChatRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
        use_cache: bool,
    ) -> Result<Cached, InferenceFacadeError> {
        // A short admission binding must not be consumed by a semantic-cache
        // lookup's independent embedding request. Constrained requests use the
        // ordinary reservation path in this first inactive slice.
        if identity.admission_constraints.is_some() {
            return Ok(Cached::Miss(None, None));
        }
        let plan = if use_cache {
            self.cache_plan(identity, alias, resolved, request).await
        } else {
            None
        };
        let Some(plan) = plan else {
            return Ok(Cached::Miss(None, None));
        };
        // Refused here as it would be when admitted, before the lookup
        // makes a paid embedding for a request the route cannot take.
        // The organization's own adapter, as admission would use: a route
        // served by its stored credentials is checked against them.
        let context = Self::context(identity, &resolved.alias, correlation_id, idempotency_key)?;
        let accounting = self.accounting.with_policy(resolved.alias.policy.clone());
        let adapter = self
            .organization_adapter(identity, &accounting, &context)
            .await?;
        accounting.with_provider(adapter).check_chat(
            identity,
            &context,
            request,
            &resolved
                .attempt_key
                .clone()
                .unwrap_or_else(|| idempotency_key.to_owned()),
        )?;
        let (hit, vector) = self
            .cache_lookup(identity, &plan, idempotency_key, correlation_id)
            .await;
        match hit {
            Some(hit) => {
                let response = self
                    .serve_hit(
                        identity,
                        resolved,
                        request,
                        idempotency_key,
                        correlation_id,
                        &hit,
                    )
                    .await?;
                Ok(Cached::Hit(Box::new(response), hit))
            }
            None => Ok(Cached::Miss(Some(plan), vector)),
        }
    }

    /// How a chat request to `name`, resolved as `resolved`, uses the
    /// cache, if it does. A key that may not call the alias is never
    /// answered from the cache either.
    async fn cache_plan(
        &self,
        identity: &VerifiedIdentity,
        name: &str,
        resolved: &Resolved,
        request: &ChatRequest,
    ) -> Option<super::semantic_cache::CachePlan> {
        let cache = self.cache.as_ref()?;
        if !identity.scopes.contains(&resolved.alias.capability) {
            return None;
        }
        let policy = &resolved.alias.policy;
        cache
            .plan(
                identity,
                name,
                policy.release_id(),
                request,
                &policy.cache_key(),
            )
            .await
    }

    /// The cached answer to `plan`'s request, exact first, then semantic;
    /// with the request's embedding when one was made, for storing on a
    /// miss. The embedding is an ordinary embeddings request of the same
    /// key, charged and traced as any (D-045), whatever the key's scopes:
    /// the administrator chose the alias. It fails quietly: without it
    /// the request is matched and stored exactly only.
    async fn cache_lookup(
        &self,
        identity: &VerifiedIdentity,
        plan: &super::semantic_cache::CachePlan,
        idempotency_key: &str,
        correlation_id: CorrelationId,
    ) -> (Option<super::semantic_cache::CacheHit>, Option<Vec<f32>>) {
        let Some(cache) = &self.cache else {
            return (None, None);
        };
        if let Some(hit) = cache.exact(identity, plan).await {
            super::semantic_cache::SemanticCache::counted(Some(&hit));
            return (Some(hit), None);
        }
        let Some((embedding_alias, text)) = &plan.semantic else {
            super::semantic_cache::SemanticCache::counted(None);
            return (None, None);
        };
        let started = std::time::Instant::now();
        let mut embedder = identity.clone();
        if !embedder.scopes.contains(&ApiKeyScope::Embeddings) {
            embedder.scopes.push(ApiKeyScope::Embeddings);
        }
        // The organization's cache policy names the embedding alias, not the
        // caller, so the caller's model access lists (D-056) do not limit it,
        // as its scopes do not.
        embedder.model_access = crate::domain::model_access::ModelAccess::unrestricted();
        let key = format!(
            "cache-embed:{}",
            hex_encode(Sha256::digest(idempotency_key.as_bytes()).as_slice())
        );
        let embedded = Box::pin(self.embeddings(
            &embedder,
            embedding_alias,
            EmbeddingRequest {
                input: vec![text.clone()],
            },
            &key,
            correlation_id,
        ))
        .await;
        let vector = match embedded {
            Ok(response) => response
                .data()
                .first()
                .map(|embedding| embedding.vector().to_vec()),
            Err(error) => {
                tracing::warn!(error = ?error, "cache embedding failed; matching exactly only");
                None
            }
        };
        let hit = match &vector {
            Some(vector) => cache.semantic(identity, plan, vector, started).await,
            None => None,
        };
        super::semantic_cache::SemanticCache::counted(hit.as_ref());
        (hit, vector)
    }

    /// Answers a request from `hit`: admitted, held and settled at zero by
    /// accounting as the request on its route's first deployment would be,
    /// with no provider and no circuit (D-045).
    async fn serve_hit(
        &self,
        identity: &VerifiedIdentity,
        resolved: &Resolved,
        request: &ChatRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
        hit: &super::semantic_cache::CacheHit,
    ) -> Result<ChatResponse, InferenceFacadeError> {
        let alias = &resolved.alias;
        let context = Self::context(identity, alias, correlation_id, idempotency_key)?;
        let usage = crate::domain::inference::UsageSnapshot::final_(
            crate::domain::inference::Usage::cache_hit(),
        )
        .ok();
        let response = ChatResponse::new(
            None,
            alias.model.clone(),
            hit.answer.choices.clone(),
            usage,
            crate::domain::inference::SafeMetadata::new(),
        )
        .map_err(|_| InferenceFacadeError::from(AccountingServiceError::InvalidPolicy))?;
        let accounted = AccountedChatRequest::new(
            resolved
                .attempt_key
                .clone()
                .unwrap_or_else(|| idempotency_key.to_owned()),
        );
        self.accounting
            .with_policy(alias.policy.clone())
            .chat_cache_hit(
                identity,
                &context,
                request,
                &accounted,
                hit.record(),
                &response,
            )
            .await?;
        Ok(response)
    }

    /// The aliases `identity`'s key may call, each with the operations it
    /// serves (chat streams under `chat`), sorted by name: those with a
    /// deployment the routing policy permits and whose model is not
    /// restricted (D-052), for operations the key's scopes cover, and that
    /// the identity's model access lists permit (D-056).
    pub async fn models(&self, identity: &VerifiedIdentity) -> Vec<ListedModel> {
        let served: Vec<(String, PublicOperation, Option<u32>)> = match &self.config {
            Some(config) => config
                .served_aliases(identity.organization_id)
                .into_iter()
                .filter_map(|served| {
                    let operation = PublicOperation::from_catalog(&served.operation)?;
                    let cap = u32::try_from(served.max_output_tokens).ok();
                    Some((served.alias, operation, cap))
                })
                .collect(),
            None => self
                .catalog
                .aliases
                .iter()
                .map(|alias| (alias.name.clone(), alias.operation, None))
                .collect(),
        };
        let mut models: Vec<ListedModel> = Vec::new();
        for (name, operation, cap) in served {
            if !identity.scopes.contains(&operation.capability())
                || !identity.model_access.permits(&name)
            {
                continue;
            }
            // The cap of the chat route itself, not a pre-D-020 stream route.
            let chat_cap = if operation == PublicOperation::Chat {
                cap
            } else {
                None
            };
            let operation = match operation {
                PublicOperation::ChatStream => PublicOperation::Chat,
                other => other,
            };
            let index = match models.iter().position(|model| model.name == name) {
                Some(index) => index,
                None => {
                    models.push(ListedModel {
                        name,
                        operations: Vec::new(),
                        max_output_tokens: None,
                    });
                    models.len() - 1
                }
            };
            let model = &mut models[index];
            if !model.operations.contains(&operation.as_str()) {
                model.operations.push(operation.as_str());
            }
            if chat_cap.is_some() {
                model.max_output_tokens = chat_cap;
            }
        }
        models.sort_by(|a, b| a.name.cmp(&b.name));
        for model in &mut models {
            model.operations.sort_unstable();
        }
        models
    }

    /// How many input tokens `request` is on `alias`'s chat route, counted
    /// as a request would be reserved: exactly, with the provider, where the
    /// route counts that way, otherwise the route's upper bound. Nothing is
    /// held, charged or traced.
    pub async fn count_chat_tokens(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        request: ChatRequest,
        correlation_id: CorrelationId,
    ) -> Result<u64, InferenceFacadeError> {
        let resolved = self
            .resolve(identity, alias, PublicOperation::Chat, None)
            .await?;
        if !identity.scopes.contains(&resolved.alias.capability) {
            return Err(InferenceFacadeError::InsufficientScope);
        }
        check_capabilities(&resolved.alias, &request)?;
        let context = Self::context(identity, &resolved.alias, correlation_id, "count-tokens")?;
        let accounting = self
            .accounting_for(identity, &resolved.alias, &context)
            .await?;
        Ok(accounting.count_chat_input(&context, &request).await?)
    }

    pub(crate) fn accounting_store(&self) -> &crate::persistence::AccountingStore {
        self.accounting.store()
    }

    pub async fn chat_stream(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        request: ChatRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
    ) -> Result<AccountedEventStream, InferenceFacadeError> {
        self.chat_stream_cached(
            identity,
            alias,
            request,
            idempotency_key,
            correlation_id,
            false,
        )
        .await
        .map(|(stream, _)| stream)
    }

    pub(crate) async fn chat_stream_native(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        request: ChatRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
        binding: std::sync::Arc<crate::domain::native_request::NativeRequestBinding>,
    ) -> Result<AccountedEventStream, InferenceFacadeError> {
        let scope = crate::domain::accounting::QuotaScope::from_identity(identity)
            .map_err(crate::persistence::AccountingStoreError::from)
            .map_err(AccountingServiceError::from)?;
        if !binding.matches(
            &scope,
            identity.end_user.as_deref(),
            identity.api_key_id.map(|id| id.0),
            identity.admission_constraints,
        ) || binding.original_key() != idempotency_key
        {
            return Err(AccountingServiceError::Store(
                crate::persistence::AccountingStoreError::IdempotencyConflict,
            )
            .into());
        }
        let resolved = self
            .resolve(
                identity,
                alias,
                PublicOperation::ChatStream,
                Some(idempotency_key),
            )
            .await?;
        check_capabilities(&resolved.alias, &request)?;
        for fallback in &resolved.fallbacks {
            check_capabilities(fallback, &request)?;
        }
        let admitted = self
            .admitted(identity, resolved, correlation_id, idempotency_key)
            .await?;
        let accounting = admitted.accounting.with_native_binding(binding);
        accounting.preflight(&admitted.context, Some(&request))?;
        Ok(Box::pin(
            accounting
                .chat_stream_routed(
                    identity,
                    admitted.context,
                    request,
                    admitted.accounted,
                    admitted.fallbacks,
                )
                .await?,
        ))
    }

    /// [`Self::chat_cached`], streamed: a hit replays its answer as events;
    /// a miss's answer is offered to the cache once its stream completes.
    pub async fn chat_stream_cached(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        request: ChatRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
        use_cache: bool,
    ) -> Result<(AccountedEventStream, CacheStatus), InferenceFacadeError> {
        let resolved = self
            .resolve(
                identity,
                alias,
                PublicOperation::ChatStream,
                Some(idempotency_key),
            )
            .await?;
        check_capabilities(&resolved.alias, &request)?;
        for fallback in &resolved.fallbacks {
            check_capabilities(fallback, &request)?;
        }
        let (plan, vector) = match self
            .answer_from_cache(
                identity,
                alias,
                &resolved,
                &request,
                idempotency_key,
                correlation_id,
                use_cache,
            )
            .await?
        {
            Cached::Hit(response, hit) => {
                let events = hit.answer.replay(response.model());
                let stream: AccountedEventStream =
                    Box::pin(futures::stream::iter(events.into_iter().map(Ok)));
                return Ok((stream, CacheStatus::Hit(hit_view(&hit))));
            }
            Cached::Miss(plan, vector) => (plan, vector),
        };
        let admitted = self
            .admitted(identity, resolved, correlation_id, idempotency_key)
            .await?;
        admitted
            .accounting
            .preflight(&admitted.context, Some(&request))?;
        let stream = admitted
            .accounting
            .chat_stream_routed(
                identity,
                admitted.context,
                request,
                admitted.accounted,
                admitted.fallbacks,
            )
            .await?;
        match (plan, &self.cache) {
            (Some(plan), Some(cache)) => {
                let stream: AccountedEventStream = Box::pin(StoringStream {
                    inner: Box::pin(stream),
                    assembler: Some(crate::domain::semantic_cache::AnswerAssembler::default()),
                    store: Some(PendingStore {
                        cache: cache.clone(),
                        identity: identity.clone(),
                        plan,
                        vector,
                        request_id: correlation_id.0,
                    }),
                });
                Ok((stream, CacheStatus::Miss))
            }
            _ => Ok((Box::pin(stream), CacheStatus::Off)),
        }
    }

    pub async fn embeddings(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        request: EmbeddingRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
    ) -> Result<EmbeddingResponse, InferenceFacadeError> {
        let resolved = self
            .resolve(
                identity,
                alias,
                PublicOperation::Embeddings,
                Some(idempotency_key),
            )
            .await?;
        let admitted = self
            .admitted(identity, resolved, correlation_id, idempotency_key)
            .await?;
        admitted.accounting.preflight(&admitted.context, None)?;
        admitted
            .accounting
            .embeddings_routed(
                identity,
                admitted.context,
                request,
                admitted.accounted,
                admitted.fallbacks,
            )
            .await
            .map_err(Into::into)
    }

    /// Images from a prompt (D-037). The request takes the first of the
    /// route's sizes and qualities matching whichever it names, the first
    /// when it names neither; every deployment the route may reach must
    /// take it, priced (where priced per image) at it, or the request is
    /// refused before anything is held. Each attempt is held at the
    /// route's dearest price for it.
    pub async fn generate_images(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        request: crate::domain::inference::ImageRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
    ) -> Result<ImageGenerationResponse, InferenceFacadeError> {
        let mut resolved = self
            .resolve(
                identity,
                alias,
                PublicOperation::ImageGeneration,
                Some(idempotency_key),
            )
            .await?;
        let option = crate::domain::catalog::select_image_option(
            &resolved.alias.image_options,
            request.size.as_deref(),
            request.quality.as_deref(),
        )
        .cloned()
        .ok_or(InferenceFacadeError::ImageOptionsUnsupported)?;
        let selection = super::accounting::ImageSelection {
            size: option.size.clone(),
            quality: option.quality.clone(),
            output_tokens: option.output_tokens,
        };
        let select = |alias: &mut PublicModelAlias| {
            let price = if alias.image_prices.is_empty() {
                0
            } else {
                crate::domain::catalog::image_price(
                    &alias.image_prices,
                    &option.size,
                    &option.quality,
                )
                .ok_or(InferenceFacadeError::ImageOptionsUnsupported)?
            };
            alias.policy = alias
                .policy
                .clone()
                .with_image_selection(selection.clone(), price)?;
            Ok::<_, InferenceFacadeError>(())
        };
        select(&mut resolved.alias)?;
        for fallback in &mut resolved.fallbacks {
            select(fallback)?;
        }
        // The hold price is the route's dearest with images priced at this
        // size and quality.
        if !resolved.fallbacks.is_empty() {
            let hold = crate::domain::accounting::PriceSnapshot::ceiling(
                std::iter::once(&resolved.alias)
                    .chain(&resolved.fallbacks)
                    .map(|alias| alias.policy.price()),
            );
            for alias in std::iter::once(&mut resolved.alias).chain(&mut resolved.fallbacks) {
                alias.policy = alias.policy.clone().with_hold_price(hold.clone());
            }
        }
        let request = ImageGenerationRequest {
            prompt: request.prompt,
            n: request.n,
            size: option.size,
            quality: option.quality,
            output_format: request.output_format,
        };
        let admitted = self
            .admitted(identity, resolved, correlation_id, idempotency_key)
            .await?;
        admitted.accounting.preflight(&admitted.context, None)?;
        admitted
            .accounting
            .image_generation_routed(
                identity,
                admitted.context,
                request,
                admitted.accounted,
                admitted.fallbacks,
            )
            .await
            .map_err(Into::into)
    }

    /// Text from an audio clip (D-038). The clip was checked and measured
    /// when the request was read; a request a deployment the route may
    /// reach cannot serve as asked ([`transcription_refusal`]) is refused
    /// before anything is held; each attempt is held at the route's dearest
    /// price.
    pub async fn transcribe(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        request: crate::domain::inference::TranscriptionRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
    ) -> Result<crate::domain::inference::TranscriptionResponse, InferenceFacadeError> {
        let resolved = self
            .resolve(
                identity,
                alias,
                PublicOperation::Transcription,
                Some(idempotency_key),
            )
            .await?;
        for alias in std::iter::once(&resolved.alias).chain(&resolved.fallbacks) {
            if let Some(why) =
                transcription_refusal(alias.provider_family.as_deref(), &alias.model, &request)
            {
                return Err(InferenceFacadeError::AudioOptionsUnsupported(why));
            }
        }
        let admitted = self
            .admitted(identity, resolved, correlation_id, idempotency_key)
            .await?;
        admitted.accounting.preflight(&admitted.context, None)?;
        admitted
            .accounting
            .transcription_routed(
                identity,
                admitted.context,
                request,
                admitted.accounted,
                admitted.fallbacks,
            )
            .await
            .map_err(Into::into)
    }

    /// Audio from text (D-038). A request a deployment the route may reach
    /// cannot serve as asked ([`speech_refusal`]) is refused before
    /// anything is held; each attempt is held at the route's dearest price.
    pub async fn speak(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        request: crate::domain::inference::SpeechRequest,
        idempotency_key: &str,
        correlation_id: CorrelationId,
    ) -> Result<crate::domain::inference::SpeechResponse, InferenceFacadeError> {
        let resolved = self
            .resolve(
                identity,
                alias,
                PublicOperation::Speech,
                Some(idempotency_key),
            )
            .await?;
        for alias in std::iter::once(&resolved.alias).chain(&resolved.fallbacks) {
            if let Some(why) =
                speech_refusal(alias.provider_family.as_deref(), &alias.model, &request)
            {
                return Err(InferenceFacadeError::AudioOptionsUnsupported(why));
            }
        }
        let admitted = self
            .admitted(identity, resolved, correlation_id, idempotency_key)
            .await?;
        admitted.accounting.preflight(&admitted.context, None)?;
        admitted
            .accounting
            .speech_routed(
                identity,
                admitted.context,
                request,
                admitted.accounted,
                admitted.fallbacks,
            )
            .await
            .map_err(Into::into)
    }
}

/// Why a deployment of `family` serving `model` cannot transcribe `request`
/// as asked (D-038), or `None`. Amazon Transcribe takes every container the
/// gateway reads but no prompt or temperature, its own languages, and clips
/// of half a second to an hour whose duration their file states; Gemini's
/// own models (not partner models or endpoints) take no MP4 or WebM, and
/// clips small enough to send inline (`domain::aws_audio`).
pub(crate) fn transcription_refusal(
    family: Option<&str>,
    model: &str,
    request: &crate::domain::inference::TranscriptionRequest,
) -> Option<&'static str> {
    use crate::domain::aws_audio;
    match family {
        Some("bedrock") => match aws_audio::AwsSpeechModel::of(model) {
            Some(aws_audio::AwsSpeechModel::Transcribe) => aws_audio::transcribe_refusal(request),
            _ => Some("a Bedrock deployment this model alias routes to does not transcribe"),
        },
        // Partner models and endpoints (`publisher/model`) are called
        // through other APIs, for chat only.
        Some("gemini") if model.contains('/') => Some(
            "a Gemini deployment this model alias routes to is a partner model or endpoint, which does not transcribe",
        ),
        Some("gemini") => aws_audio::gemini_transcription_refusal(request),
        _ => None,
    }
}

/// Why a deployment of `family` serving `model` cannot speak `request` as
/// asked (D-038), or `None`. Gemini's speech models return 24 kHz PCM only,
/// which the gateway passes on raw or wraps as WAV, and take neither a
/// speed nor separate instructions; Amazon Polly's limits are
/// [`crate::domain::aws_audio::polly_refusal`]'s.
pub(crate) fn speech_refusal(
    family: Option<&str>,
    model: &str,
    request: &crate::domain::inference::SpeechRequest,
) -> Option<&'static str> {
    use crate::domain::inference::SpeechFormat;
    if family == Some("bedrock") {
        return match crate::domain::aws_audio::AwsSpeechModel::of(model) {
            Some(crate::domain::aws_audio::AwsSpeechModel::Polly(_)) => {
                crate::domain::aws_audio::polly_refusal(request)
            }
            _ => Some("a Bedrock deployment this model alias routes to does not speak"),
        };
    }
    if family != Some("gemini") {
        return None;
    }
    if !matches!(
        request.response_format,
        SpeechFormat::Wav | SpeechFormat::Pcm
    ) {
        return Some(
            "a Gemini speech deployment this model alias routes to returns wav or pcm only",
        );
    }
    if request.speed.is_some() {
        return Some("a Gemini speech deployment this model alias routes to takes no speed");
    }
    if request.instructions.is_some() {
        return Some(
            "a Gemini speech deployment this model alias routes to takes no instructions; say how to speak in the input",
        );
    }
    None
}

/// Checks batch lines against the adapter their route reaches, from
/// [`InferenceFacade::batch_line_check`].
pub(crate) struct BatchLineCheck {
    context: InferenceContext,
    adapter: std::sync::Arc<dyn crate::provider::InferenceProviderAdapter>,
}

impl BatchLineCheck {
    /// Whether the adapter takes `request`, as a single request: it
    /// refuses locally what it would refuse at send time.
    pub(crate) fn check(
        &self,
        request: &crate::domain::batch::LineRequest,
    ) -> Result<(), crate::domain::inference::ProviderError> {
        match request {
            crate::domain::batch::LineRequest::Chat(request) => {
                self.adapter.validate_chat_request(&self.context, request)
            }
            // Embeddings have no local check beyond the request's own.
            crate::domain::batch::LineRequest::Embeddings(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcription_refusals_come_before_the_hold() {
        let request = crate::domain::inference::TranscriptionRequest {
            audio: crate::domain::media::AudioInput::new(
                crate::provider::audio::wav_from_pcm(&[0; 48_000]),
                None,
            )
            .unwrap(),
            language: None,
            prompt: None,
            temperature: Some(0.2),
        };
        // Gemini's own models transcribe, with a temperature; its partner
        // models and endpoints do not.
        assert_eq!(
            transcription_refusal(Some("gemini"), "gemini-2.5-flash", &request),
            None
        );
        assert!(
            transcription_refusal(Some("gemini"), "anthropic/claude-haiku-4-5", &request).is_some()
        );
        assert!(transcription_refusal(Some("gemini"), "endpoints/12", &request).is_some());
        // Transcribe takes no temperature; a Bedrock chat model does not
        // transcribe.
        assert!(transcription_refusal(Some("bedrock"), "transcribe.standard", &request).is_some());
        assert!(transcription_refusal(Some("bedrock"), "amazon.nova-pro-v1:0", &request).is_some());
        assert_eq!(
            transcription_refusal(Some("openai"), "whisper-1", &request),
            None
        );
    }
    use crate::domain::identity::{OrganizationId, ServiceAccountId};

    #[test]
    fn test_catalog_binds_distinct_operation_routes_and_capabilities() {
        let catalog = PublicModelCatalog::for_tests(AccountingPolicy::for_tests());
        let chat = catalog
            .resolve("chat-default", PublicOperation::Chat)
            .unwrap();
        let embeddings = catalog
            .resolve("embedding-default", PublicOperation::Embeddings)
            .unwrap();
        assert_eq!(chat.capability, ApiKeyScope::Inference);
        assert_eq!(embeddings.capability, ApiKeyScope::Embeddings);
        assert_ne!(chat.deployment, embeddings.deployment);
        assert_ne!(chat.model, embeddings.model);
        assert!(
            catalog
                .resolve("chat-default", PublicOperation::Embeddings)
                .is_none()
        );
    }

    // `family`/`chat_input_count_mode` are parameterized because catalog
    // validation only ever produces `ProviderApiExact` for families with a
    // real provider-side counting endpoint (e.g. Anthropic), and only ever
    // produces `Unsupported` for families without one (e.g. OpenAI) — see
    // `CatalogManifest`'s validation in `src/domain/catalog.rs`. Fixtures
    // here must respect that pairing to stay representative of what the
    // catalog can actually produce.
    fn catalog_route(
        family: &str,
        operation: &str,
        chat_input_count_mode: ChatInputCountMode,
    ) -> ResolvedCatalogRoute {
        ResolvedCatalogRoute {
            release_id: uuid::Uuid::new_v4(),
            route_id: uuid::Uuid::new_v4(),
            digest: crate::domain::catalog::CatalogDigest([0; 32]),
            deployment_id: uuid::Uuid::new_v4(),
            deployment: "test-deployment".into(),
            model: "test-model".into(),
            adapter_instance_key: "test-primary".into(),
            family: family.into(),
            operation: operation.into(),
            price_id: uuid::Uuid::new_v4(),
            source: "test".into(),
            price_override_id: None,
            max_input_bytes: 4096,
            max_output_tokens: 32,
            max_tokens_per_byte: 1,
            tokenizer: "configured".into(),
            reservation_ttl_seconds: 17,
            chat_input_count_mode,
            reasoning_allowance_tokens: 0,
            tools: false,
            images: false,
            structured_output: false,
            reasoning_efforts: Vec::new(),
            image_options: Vec::new(),
            image_prices: Vec::new(),
            audio_input: false,
            realtime: Default::default(),
            mixed_tool_call_ids: false,
            tool_option_refusals: Default::default(),
            price: crate::domain::accounting::PriceSnapshot::new(1, 1, 0).unwrap(),
            currency: crate::domain::accounting::Currency::new("USD").unwrap(),
        }
    }

    #[test]
    fn exact_count_mode_catalog_chat_route_reaches_configured_adapter() {
        let alias = PublicModelCatalog::from_route(
            catalog_route("anthropic", "chat", ChatInputCountMode::ProviderApiExact),
            &AccountingPolicy::for_tests(),
        )
        .expect("exact-count-mode chat route should resolve");
        let context = InferenceFacade::context(
            &VerifiedIdentity {
                admission_constraints: None,
                model_access: Default::default(),
                organization_id: OrganizationId::new(),
                service_account_id: ServiceAccountId::new(),
                team_id: None,
                api_key_id: None,
                scopes: vec![ApiKeyScope::Inference],
                end_user: None,
                idempotency: Default::default(),
            },
            &alias,
            CorrelationId::new(),
            "chat-key",
        )
        .expect("exact-count-mode chat route should build a provider context");

        assert_eq!(alias.operation, PublicOperation::Chat);
        assert_eq!(
            context.adapter_instance_key.as_deref(),
            Some("test-primary")
        );
        assert_eq!(context.provider_family.as_deref(), Some("anthropic"));
    }

    #[test]
    fn unsupported_count_mode_catalog_chat_route_reaches_configured_adapter() {
        // Regression test for the routing gap Greptile flagged: catalog
        // validation rejects `ProviderApiExact` for families with no
        // provider-side counting endpoint (OpenAI among them), so
        // `from_route` must accept `Unsupported`-mode chat/chat_stream
        // routes rather than requiring `ProviderApiExact` unconditionally.
        let alias = PublicModelCatalog::from_route(
            catalog_route("openai", "chat", ChatInputCountMode::Unsupported),
            &AccountingPolicy::for_tests(),
        )
        .expect("unsupported-count-mode chat route should resolve");
        let context = InferenceFacade::context(
            &VerifiedIdentity {
                admission_constraints: None,
                model_access: Default::default(),
                organization_id: OrganizationId::new(),
                service_account_id: ServiceAccountId::new(),
                team_id: None,
                api_key_id: None,
                scopes: vec![ApiKeyScope::Inference],
                end_user: None,
                idempotency: Default::default(),
            },
            &alias,
            CorrelationId::new(),
            "chat-key",
        )
        .expect("unsupported-count-mode chat route should build a provider context");

        assert_eq!(alias.operation, PublicOperation::Chat);
        assert_eq!(context.provider_family.as_deref(), Some("openai"));
    }

    #[test]
    fn exact_count_mode_catalog_stream_route_reaches_configured_adapter() {
        let alias = PublicModelCatalog::from_route(
            catalog_route(
                "anthropic",
                "chat_stream",
                ChatInputCountMode::ProviderApiExact,
            ),
            &AccountingPolicy::for_tests(),
        )
        .expect("exact-count-mode stream route should resolve");
        let context = InferenceFacade::context(
            &VerifiedIdentity {
                admission_constraints: None,
                model_access: Default::default(),
                organization_id: OrganizationId::new(),
                service_account_id: ServiceAccountId::new(),
                team_id: None,
                api_key_id: None,
                scopes: vec![ApiKeyScope::Inference],
                end_user: None,
                idempotency: Default::default(),
            },
            &alias,
            CorrelationId::new(),
            "stream-key",
        )
        .expect("exact-count-mode stream route should build a provider context");

        assert_eq!(alias.operation, PublicOperation::ChatStream);
        assert_eq!(
            context.adapter_instance_key.as_deref(),
            Some("test-primary")
        );
        assert_eq!(context.provider_family.as_deref(), Some("anthropic"));
    }

    #[test]
    fn provider_attempt_idempotency_key_is_scoped_by_identity_and_adapter() {
        let base_identity = VerifiedIdentity {
            admission_constraints: None,
            model_access: Default::default(),
            organization_id: OrganizationId::new(),
            service_account_id: ServiceAccountId::new(),
            team_id: None,
            api_key_id: None,
            scopes: vec![ApiKeyScope::Inference],
            end_user: None,
            idempotency: Default::default(),
        };
        let same_identity = base_identity.clone();
        let other_org_identity = VerifiedIdentity {
            organization_id: OrganizationId::new(),
            ..base_identity.clone()
        };
        let other_service_account_identity = VerifiedIdentity {
            service_account_id: ServiceAccountId::new(),
            ..base_identity.clone()
        };
        let alias = PublicModelAlias {
            name: "chat".into(),
            operation: PublicOperation::Chat,
            capability: ApiKeyScope::Inference,
            deployment: "deployment".into(),
            model: "model".into(),
            adapter_instance_key: Some("openai-primary".into()),
            provider_family: Some("openai".into()),
            tools: false,
            images: false,
            structured_output: false,
            reasoning_efforts: Vec::new(),
            image_options: Vec::new(),
            image_prices: Vec::new(),
            audio_input: false,
            realtime: Default::default(),
            mixed_tool_call_ids: false,
            tool_option_refusals: Default::default(),
            policy: AccountingPolicy::for_tests(),
        };
        let other_alias = PublicModelAlias {
            adapter_instance_key: Some("openai-secondary".into()),
            ..alias.clone()
        };

        let base = provider_attempt_idempotency_key(&base_identity, &alias, "client-key")
            .expect("provider attempt key");
        let same = provider_attempt_idempotency_key(&same_identity, &alias, "client-key")
            .expect("provider attempt key");
        let other_org = provider_attempt_idempotency_key(&other_org_identity, &alias, "client-key")
            .expect("provider attempt key");
        let other_service_account =
            provider_attempt_idempotency_key(&other_service_account_identity, &alias, "client-key")
                .expect("provider attempt key");
        let other_adapter =
            provider_attempt_idempotency_key(&base_identity, &other_alias, "client-key")
                .expect("provider attempt key");

        assert_eq!(base, same);
        assert_ne!(base, other_org);
        assert_ne!(base, other_service_account);
        assert_ne!(base, other_adapter);
    }

    #[test]
    fn a_reasoning_effort_is_taken_only_where_the_route_lists_it() {
        use crate::domain::inference::ReasoningEffort;
        let alias = |efforts: Vec<ReasoningEffort>| PublicModelAlias {
            name: "chat".into(),
            operation: PublicOperation::Chat,
            capability: ApiKeyScope::Inference,
            deployment: "deployment".into(),
            model: "model".into(),
            adapter_instance_key: Some("key".into()),
            provider_family: Some("openai".into()),
            tools: false,
            images: false,
            structured_output: false,
            reasoning_efforts: efforts,
            image_options: Vec::new(),
            image_prices: Vec::new(),
            audio_input: false,
            realtime: Default::default(),
            mixed_tool_call_ids: false,
            tool_option_refusals: Default::default(),
            policy: AccountingPolicy::for_tests(),
        };
        let asking = |effort| ChatRequest {
            reasoning_effort: Some(effort),
            ..Default::default()
        };
        let some = alias(vec![ReasoningEffort::Low, ReasoningEffort::High]);
        assert!(check_capabilities(&some, &asking(ReasoningEffort::Low)).is_ok());
        assert!(check_capabilities(&some, &asking(ReasoningEffort::High)).is_ok());
        assert!(matches!(
            check_capabilities(&some, &asking(ReasoningEffort::Medium)),
            Err(InferenceFacadeError::ReasoningEffortUnsupported)
        ));
        // A request that asks for none is served anywhere.
        assert!(check_capabilities(&alias(Vec::new()), &ChatRequest::default()).is_ok());
        assert!(matches!(
            check_capabilities(&alias(Vec::new()), &asking(ReasoningEffort::None)),
            Err(InferenceFacadeError::ReasoningEffortUnsupported)
        ));
    }

    #[test]
    fn tool_refusals_follow_the_wire_and_the_routes_call_id_dialects() {
        use crate::domain::inference::{ToolChoice, ToolDefinition};
        let alias = |family: &str, model: &str| PublicModelAlias {
            name: "chat".into(),
            operation: PublicOperation::Chat,
            capability: ApiKeyScope::Inference,
            deployment: "deployment".into(),
            model: model.into(),
            adapter_instance_key: Some("key".into()),
            provider_family: Some(family.into()),
            tools: true,
            images: true,
            structured_output: true,
            reasoning_efforts: crate::domain::inference::ReasoningEffort::ALL.to_vec(),
            image_options: Vec::new(),
            image_prices: Vec::new(),
            audio_input: true,
            realtime: Default::default(),
            mixed_tool_call_ids: false,
            tool_option_refusals: Default::default(),
            policy: AccountingPolicy::for_tests(),
        };
        let serial = ChatRequest {
            tools: vec![ToolDefinition {
                name: "get_weather".into(),
                description: None,
                parameters: serde_json::json!({"type": "object"}),
            }],
            parallel_tool_calls: Some(false),
            ..Default::default()
        };
        let refused = |alias: &PublicModelAlias, request: &ChatRequest| {
            matches!(
                check_tools(alias, request),
                Err(InferenceFacadeError::ToolsUnsupported(_))
            )
        };
        // Claude on an Agent Platform account goes over Anthropic's API.
        assert!(!refused(
            &alias("gemini", "anthropic/claude-haiku-4-5@20251001"),
            &serial
        ));
        assert!(refused(&alias("gemini", "gemini-2.5-flash"), &serial));
        assert!(refused(
            &alias("bedrock", "anthropic.claude-haiku-4-5-20251001-v1:0"),
            &ChatRequest {
                parallel_tool_calls: None,
                tool_choice: Some(ToolChoice::None),
                ..serial.clone()
            }
        ));
        // Claude first, Bedrock behind it: the route refuses what Converse
        // cannot do, though the preferred deployment could.
        let claude_then_bedrock = PublicModelAlias {
            tool_option_refusals: crate::domain::catalog::ToolOptionRefusals::of(
                "bedrock",
                "anthropic.claude-haiku-4-5-20251001-v1:0",
            ),
            ..alias("anthropic", "claude-haiku-4-5")
        };
        assert!(!refused(&alias("anthropic", "claude-haiku-4-5"), &serial));
        assert!(refused(&claude_then_bedrock, &serial));
        let none = ChatRequest {
            parallel_tool_calls: None,
            tool_choice: Some(ToolChoice::None),
            ..serial.clone()
        };
        match check_tools(&claude_then_bedrock, &none) {
            Err(InferenceFacadeError::ToolsUnsupported(detail)) => {
                assert!(detail.contains("tool_choice none"), "{detail}");
            }
            _ => unreachable!(),
        }
        // A route mixing Gemini's call ids with others' takes no tools.
        let mixed = PublicModelAlias {
            mixed_tool_call_ids: true,
            tool_option_refusals: Default::default(),
            ..alias("openai", "gpt-4o")
        };
        let plain = ChatRequest {
            parallel_tool_calls: None,
            ..serial.clone()
        };
        assert!(refused(&mixed, &plain));
        match check_tools(&mixed, &plain) {
            Err(InferenceFacadeError::ToolsUnsupported(detail)) => {
                assert!(detail.contains("must share a provider family"));
            }
            _ => unreachable!(),
        }
        // Without tools, the route serves as before.
        assert!(check_tools(&mixed, &ChatRequest::default()).is_ok());
    }

    /// `top_k` (D-057) is refused before anything is reserved by a route
    /// with a deployment that has no such option, never dropped.
    #[test]
    fn top_k_is_refused_by_a_route_that_cannot_take_it() {
        let alias = |family: &str, model: &str| PublicModelAlias {
            name: "chat".into(),
            operation: PublicOperation::Chat,
            capability: ApiKeyScope::Inference,
            deployment: "deployment".into(),
            model: model.into(),
            adapter_instance_key: Some("key".into()),
            provider_family: Some(family.into()),
            tools: true,
            images: true,
            structured_output: true,
            reasoning_efforts: crate::domain::inference::ReasoningEffort::ALL.to_vec(),
            image_options: Vec::new(),
            image_prices: Vec::new(),
            audio_input: true,
            realtime: Default::default(),
            mixed_tool_call_ids: false,
            tool_option_refusals: Default::default(),
            policy: AccountingPolicy::for_tests(),
        };
        let top_k = ChatRequest {
            messages: vec![crate::domain::inference::ChatMessage::text(
                crate::domain::inference::ChatRole::User,
                "hi",
            )],
            sampling: crate::domain::inference::Sampling {
                top_k: Some(40),
                ..Default::default()
            },
            ..Default::default()
        };
        let refusal = |alias: &PublicModelAlias, request: &ChatRequest| match check_capabilities(
            alias, request,
        ) {
            Err(InferenceFacadeError::SamplingUnsupported(detail)) => Some(detail),
            Ok(()) => None,
            Err(other) => panic!("unexpected {other:?}"),
        };
        for (family, model) in [
            ("openai", "gpt-4o"),
            ("azure-openai", "gpt-4o"),
            ("azure-ai-foundry", "Llama-3.3-70B-Instruct"),
            ("bedrock", "meta.llama4-maverick-17b-instruct-v1:0"),
            ("gemini", "mistralai/mistral-medium-3@001"),
        ] {
            let detail = refusal(&alias(family, model), &top_k)
                .unwrap_or_else(|| panic!("{family} {model} took top_k"));
            assert!(detail.contains("top_k"), "{detail}");
        }
        for (family, model) in [
            ("anthropic", "claude-haiku-4-5"),
            ("gemini", "gemini-2.5-flash"),
            ("gemini", "anthropic/claude-haiku-4-5@20251001"),
            ("bedrock", "us.anthropic.claude-haiku-4-5-20251001-v1:0"),
            ("bedrock", "amazon.nova-pro-v1:0"),
            ("openai-compatible", "qwen"),
            ("bedrock-mantle", "openai.gpt-oss-120b"),
        ] {
            assert_eq!(
                refusal(&alias(family, model), &top_k),
                None,
                "{family} {model}"
            );
        }
        // A deployment behind the preferred one refuses for the route.
        let claude_then_openai = PublicModelAlias {
            tool_option_refusals: crate::domain::catalog::ToolOptionRefusals::of(
                "openai", "gpt-4o",
            ),
            ..alias("anthropic", "claude-haiku-4-5")
        };
        assert!(refusal(&claude_then_openai, &top_k).is_some());
        // Without top_k, every route serves the other options.
        let other = ChatRequest {
            sampling: crate::domain::inference::Sampling {
                top_p: Some(0.5),
                stop: vec!["END".into()],
                seed: Some(1),
                ..Default::default()
            },
            ..top_k.clone()
        };
        assert_eq!(refusal(&alias("openai", "gpt-4o"), &other), None);
    }

    #[tokio::test]
    async fn an_open_circuit_refuses_before_anything_is_reserved() {
        // Any database use fails fast: the pool never connects.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy("postgres://gateway_app:opaque-test-value@127.0.0.1:1/gateway")
            .unwrap();
        let facade = InferenceFacade::new(AccountingService::new(
            crate::persistence::AccountingStore::new(pool),
            std::sync::Arc::new(crate::provider::UnavailableProviderAdapter),
            AccountingPolicy::for_tests(),
        ));
        let identity = |organization_id| VerifiedIdentity {
            admission_constraints: None,
            model_access: Default::default(),
            organization_id,
            service_account_id: ServiceAccountId::new(),
            team_id: None,
            api_key_id: None,
            scopes: vec![ApiKeyScope::Inference],
            end_user: None,
            idempotency: Default::default(),
        };
        let tripped = identity(OrganizationId::new());
        let alias = facade
            .resolve(&tripped, "chat-default", PublicOperation::Chat, None)
            .await
            .unwrap()
            .alias;
        let context =
            InferenceFacade::context(&tripped, &alias, CorrelationId::new(), "key").unwrap();
        facade.breakers.trip(tripped.organization_id, &context);
        let request = || ChatRequest {
            messages: vec![],
            temperature: None,
            max_tokens: None,
            ..Default::default()
        };

        let refused = facade
            .chat(
                &tripped,
                "chat-default",
                request(),
                "key",
                CorrelationId::new(),
            )
            .await;
        assert!(
            matches!(
                refused,
                Err(InferenceFacadeError::CircuitOpen { retry_after_seconds }) if retry_after_seconds > 0
            ),
            "{refused:?}"
        );
        // Another organization's circuit is closed; its request reaches the
        // store.
        let other = facade
            .chat(
                &identity(OrganizationId::new()),
                "chat-default",
                request(),
                "key",
                CorrelationId::new(),
            )
            .await;
        assert!(
            !matches!(other, Err(InferenceFacadeError::CircuitOpen { .. })),
            "{other:?}"
        );
    }
}
