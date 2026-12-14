//! Semantic caching (D-045): an organization's cache policy, which chat
//! requests may be answered from the cache, the keys they are found by, and
//! the answer as it is sealed.
//!
//! The cache is off until an owner or admin turns it on and lists the
//! aliases it covers, each matched exactly or, through the organization's
//! embedding alias, semantically: only the last user message may differ,
//! and its vector must be at least the alias's threshold similar. Entries
//! are shared in a scope (the organization, a service account, or one end
//! user of one) and expire after the alias's TTL.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::domain::{
    identity::{OrganizationId, ServiceAccountId, VerifiedIdentity},
    inference::{
        ChatChoice, ChatMessage, ChatRequest, ChatRole, ChatStreamEvent, ChoiceFinished,
        ContentPart, FinishReason, ResponseCompletion, ResponseStarted, SafeMetadata,
        StreamChoiceDelta, ToolCall, ToolCallDelta, Usage, UsageSnapshot,
    },
};

type HmacSha256 = Hmac<Sha256>;

pub const DEFAULT_SIMILARITY_THRESHOLD: f32 = 0.95;
pub const MIN_SIMILARITY_THRESHOLD: f32 = 0.80;
pub const DEFAULT_TTL_SECONDS: u32 = 86_400;
pub const MIN_TTL_SECONDS: u32 = 60;
pub const MAX_TTL_SECONDS: u32 = 30 * 86_400;
/// Aliases one policy may list.
pub const MAX_ALIASES: usize = 200;
pub const MAX_ALIAS_BYTES: usize = 255;
/// The largest answer kept, as its JSON document.
pub const MAX_CONTENT_BYTES: usize = 256 * 1024;
/// The newest live entries of one prefix a semantic lookup compares.
pub const SEMANTIC_CANDIDATES: i64 = 256;
/// The request header a client sends to keep one request out of the cache.
pub const CACHE_HEADER: &str = "gateway-cache";
/// The version of the stored answer document.
pub const FORMAT: u32 = 1;
const KEY_INFO: &[u8] = b"gateway semantic cache key v1";
const CONTENT_AAD_CONTEXT: &str = "gateway-cache-content-v1";

/// How an alias's requests are matched.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheMode {
    /// The same request, byte for byte once normalized.
    #[default]
    Exact,
    /// Exact, then the nearest request that differs only in its last user
    /// message, above the alias's similarity threshold.
    Semantic,
}

/// Who shares an alias's cached answers, always within one organization.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheScope {
    #[default]
    Organization,
    ServiceAccount,
    /// One end user (`Gateway-End-User`, D-028) of one service account; a
    /// request naming none shares its service account's.
    EndUser,
}

/// One alias's cache settings.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AliasCacheSetting {
    pub alias: String,
    #[serde(default)]
    pub mode: CacheMode,
    #[serde(default = "threshold_default")]
    pub similarity_threshold: f32,
    #[serde(default = "ttl_default")]
    pub ttl_seconds: u32,
    #[serde(default)]
    pub scope: CacheScope,
    /// Whether requests with a temperature other than zero (or none) are
    /// cached too; off, only `temperature: 0` requests are.
    #[serde(default)]
    pub sampled_requests: bool,
}

const fn threshold_default() -> f32 {
    DEFAULT_SIMILARITY_THRESHOLD
}

const fn ttl_default() -> u32 {
    DEFAULT_TTL_SECONDS
}

/// The policy as set: a write replaces the whole policy.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CachePolicyInput {
    pub enabled: bool,
    #[serde(default)]
    pub embedding_alias: Option<String>,
    #[serde(default)]
    pub aliases: Vec<AliasCacheSetting>,
}

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum CachePolicyError {
    #[error("at most 200 aliases")]
    TooManyAliases,
    #[error("an alias name must be 1 to 255 bytes without surrounding spaces")]
    AliasName,
    #[error("an alias is listed twice")]
    DuplicateAlias,
    #[error("similarity_threshold must be between 0.80 and 1.00")]
    Threshold,
    #[error("ttl_seconds must be between 60 and 2592000")]
    Ttl,
    #[error("a semantic alias needs embedding_alias")]
    EmbeddingAliasRequired,
    #[error("embedding_alias must be 1 to 255 bytes without surrounding spaces")]
    EmbeddingAliasName,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_ALIAS_BYTES && name.trim() == name
}

impl CachePolicyInput {
    /// Checks the input and returns it with its aliases sorted by name.
    pub fn validate(mut self) -> Result<Self, CachePolicyError> {
        if self.aliases.len() > MAX_ALIASES {
            return Err(CachePolicyError::TooManyAliases);
        }
        if self
            .embedding_alias
            .as_deref()
            .is_some_and(|name| !valid_name(name))
        {
            return Err(CachePolicyError::EmbeddingAliasName);
        }
        for setting in &self.aliases {
            if !valid_name(&setting.alias) {
                return Err(CachePolicyError::AliasName);
            }
            if !setting.similarity_threshold.is_finite()
                || !(MIN_SIMILARITY_THRESHOLD..=1.0).contains(&setting.similarity_threshold)
            {
                return Err(CachePolicyError::Threshold);
            }
            if !(MIN_TTL_SECONDS..=MAX_TTL_SECONDS).contains(&setting.ttl_seconds) {
                return Err(CachePolicyError::Ttl);
            }
            if setting.mode == CacheMode::Semantic && self.embedding_alias.is_none() {
                return Err(CachePolicyError::EmbeddingAliasRequired);
            }
        }
        self.aliases.sort_by(|a, b| a.alias.cmp(&b.alias));
        if self
            .aliases
            .windows(2)
            .any(|pair| pair[0].alias == pair[1].alias)
        {
            return Err(CachePolicyError::DuplicateAlias);
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CachePolicyView {
    pub enabled: bool,
    pub embedding_alias: Option<String>,
    pub aliases: Vec<AliasCacheSetting>,
    /// 0 until the policy is first set; then the `ETag` version.
    pub version: u64,
    pub updated_at: Option<DateTime<Utc>>,
}

impl CachePolicyView {
    /// An organization that never set a policy caches nothing.
    pub fn unset() -> Self {
        Self {
            enabled: false,
            embedding_alias: None,
            aliases: Vec::new(),
            version: 0,
            updated_at: None,
        }
    }

    /// The settings `alias` is cached under, while the cache is on.
    pub fn setting(&self, alias: &str) -> Option<&AliasCacheSetting> {
        if !self.enabled {
            return None;
        }
        self.aliases.iter().find(|setting| setting.alias == alias)
    }

    /// The aliases whose live entries a change from `self` to `next` must
    /// invalidate, or `None` for every entry (the cache turned off).
    pub fn invalidated_by(&self, next: &CachePolicyInput) -> Option<Vec<String>> {
        if !next.enabled {
            return None;
        }
        Some(
            self.aliases
                .iter()
                .filter(|old| !next.aliases.iter().any(|new| new.alias == old.alias))
                .map(|old| old.alias.clone())
                .collect(),
        )
    }
}

/// Why a request is not cached.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Uncacheable {
    /// A message carries an image or audio.
    Media,
    /// A message is a tool result or carries tool calls.
    ToolTurn,
    /// Its temperature is not zero and the alias caches only zero.
    Sampled,
    /// It has no messages.
    Empty,
}

/// Whether `request` may be answered from, and stored in, the cache of an
/// alias with `setting`.
pub fn cacheable(request: &ChatRequest, setting: &AliasCacheSetting) -> Result<(), Uncacheable> {
    if request.messages.is_empty() {
        return Err(Uncacheable::Empty);
    }
    for message in &request.messages {
        if message
            .parts
            .iter()
            .any(|part| !matches!(part, ContentPart::Text(_)))
        {
            return Err(Uncacheable::Media);
        }
        if message.role == ChatRole::Tool
            || !message.tool_calls.is_empty()
            || message.tool_call_id.is_some()
        {
            return Err(Uncacheable::ToolTurn);
        }
    }
    if !setting.sampled_requests && request.temperature != Some(0.0) {
        return Err(Uncacheable::Sampled);
    }
    Ok(())
}

/// The text a semantic match compares: the last message, when it is the
/// user's.
pub fn semantic_text(request: &ChatRequest) -> Option<&str> {
    request
        .messages
        .last()
        .filter(|message| message.role == ChatRole::User && !message.content.trim().is_empty())
        .map(|message| message.content.as_str())
}

/// The scope an entry of `identity`'s request is shared in. An end user's
/// id is kept as a digest: a partition only has to match.
pub fn partition(scope: CacheScope, identity: &VerifiedIdentity) -> String {
    let account = identity.service_account_id.0;
    match (scope, identity.end_user.as_deref()) {
        (CacheScope::Organization, _) => "org".to_owned(),
        (CacheScope::ServiceAccount, _) | (CacheScope::EndUser, None) => format!("sa:{account}"),
        (CacheScope::EndUser, Some(end_user)) => {
            end_user_partition(identity.service_account_id, end_user)
        }
    }
}

/// The partition of one end user of a service account: what a revocation
/// ends (D-046). The app's ID is hashed, never stored here.
pub fn end_user_partition(service_account_id: ServiceAccountId, end_user: &str) -> String {
    let digest = Sha256::digest(end_user.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sa:{}:eu:{hex}", service_account_id.0)
}

/// The key the cache's digests are made under, derived from the
/// accounting fingerprint key so that each deployment's digests differ and
/// the database alone confirms no guessed prompt.
pub fn derive_key(fingerprint_key: &[u8; 32]) -> [u8; 32] {
    let hkdf = hkdf::Hkdf::<Sha256>::new(None, fingerprint_key);
    let mut key = <[u8; 32]>::default();
    hkdf.expand(KEY_INFO, &mut key)
        .expect("HKDF-SHA256 supports a 32-byte output");
    key
}

/// The two digests a request is found by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CacheKeys {
    /// The whole request.
    pub exact: [u8; 32],
    /// The request without its last message's text, for semantic matches.
    pub prefix: [u8; 32],
}

#[derive(Serialize)]
struct KeyMaterial<'a> {
    v: u32,
    alias: &'a str,
    release: Option<Uuid>,
    partition: &'a str,
    request: &'a ChatRequest,
    /// Set for the prefix key: the last message's role, its text left out.
    last_role: Option<ChatRole>,
}

/// The digests of `request` to `alias`, served by catalog release
/// `release`, in `partition`.
pub fn keys(
    key: &[u8; 32],
    alias: &str,
    release: Option<Uuid>,
    partition: &str,
    request: &ChatRequest,
) -> CacheKeys {
    let digest = |material: &KeyMaterial<'_>| -> [u8; 32] {
        let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
        mac.update(&serde_json::to_vec(material).unwrap_or_default());
        mac.finalize().into_bytes().into()
    };
    let exact = digest(&KeyMaterial {
        v: 1,
        alias,
        release,
        partition,
        request,
        last_role: None,
    });
    let mut prefix_request = request.clone();
    let last_role = prefix_request.messages.pop().map(|message| message.role);
    let prefix = digest(&KeyMaterial {
        v: 1,
        alias,
        release,
        partition,
        request: &prefix_request,
        last_role,
    });
    CacheKeys { exact, prefix }
}

/// Cosine similarity of two vectors of one length; `None` when they differ
/// in length or either is all zeros.
pub fn cosine(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let (mut dot, mut na, mut nb) = (0_f64, 0_f64, 0_f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    Some((dot / (na.sqrt() * nb.sqrt())).clamp(-1.0, 1.0) as f32)
}

/// How a hit matched.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheMatch {
    Exact,
    Semantic,
}

impl CacheMatch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Semantic => "semantic",
        }
    }
}

/// The tokens an answer first cost.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OriginalUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

impl OriginalUsage {
    pub fn of(usage: Option<&Usage>) -> Self {
        Self {
            input_tokens: usage
                .and_then(Usage::input_tokens)
                .and_then(|counter| counter.value()),
            output_tokens: usage
                .and_then(Usage::output_tokens)
                .and_then(|counter| counter.value()),
        }
    }
}

/// The sealed document: what came back, and what it cost.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CachedAnswer {
    pub format: u32,
    pub choices: Vec<ChatChoice>,
    pub original_usage: OriginalUsage,
}

impl CachedAnswer {
    /// The answer to keep of `choices`, if it may be kept: at least one
    /// choice, each finished with `stop` or `tool_calls`, within
    /// [`MAX_CONTENT_BYTES`]. Returns the document's bytes too.
    pub fn storable(choices: Vec<ChatChoice>, usage: OriginalUsage) -> Option<(Self, Vec<u8>)> {
        if choices.is_empty()
            || !choices.iter().all(|choice| {
                choice
                    .finish_reason
                    .as_ref()
                    .is_some_and(|reason| matches!(reason.as_str(), "stop" | "tool_calls"))
            })
        {
            return None;
        }
        let answer = Self {
            format: FORMAT,
            choices,
            original_usage: usage,
        };
        let bytes = serde_json::to_vec(&answer).ok()?;
        (bytes.len() <= MAX_CONTENT_BYTES).then_some((answer, bytes))
    }

    /// The events a streamed hit replays: the answer whole, each choice in
    /// one delta, then a zero usage.
    pub fn replay(&self, model: &str) -> Vec<ChatStreamEvent> {
        let mut events = Vec::new();
        if let Ok(started) = ResponseStarted::new(None, model.to_owned(), SafeMetadata::new()) {
            events.push(ChatStreamEvent::ResponseStarted(started));
        }
        for choice in &self.choices {
            if !choice.message.content.is_empty()
                || choice.refusal.is_some()
                || !choice.annotations.is_empty()
            {
                events.push(ChatStreamEvent::ChoiceDelta(StreamChoiceDelta {
                    choice_index: choice.index,
                    content_delta: (!choice.message.content.is_empty())
                        .then(|| choice.message.content.clone()),
                    refusal_delta: choice.refusal.clone(),
                    reasoning_delta: None,
                    annotations: choice.annotations.clone(),
                }));
            }
            for (index, call) in choice.tool_calls.iter().enumerate() {
                events.push(ChatStreamEvent::ToolCallDelta(ToolCallDelta {
                    choice_index: choice.index,
                    tool_call_index: u32::try_from(index).unwrap_or(u32::MAX),
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments_delta: call.arguments.clone(),
                }));
            }
            let reason = choice
                .finish_reason
                .clone()
                .unwrap_or_else(|| FinishReason::new("stop"));
            if let Ok(finished) = ChoiceFinished::new(choice.index, reason) {
                events.push(ChatStreamEvent::ChoiceFinished(finished));
            }
        }
        let usage = UsageSnapshot::final_(Usage::cache_hit()).ok();
        if let Some(usage) = usage {
            events.push(ChatStreamEvent::Usage(usage));
        }
        if let Ok(completed) = ResponseCompletion::new(None, model.to_owned(), usage) {
            events.push(ChatStreamEvent::ResponseCompleted(completed));
        }
        events
    }
}

/// Assembles a streamed answer's choices from its events, for the cache.
/// It stops (and keeps nothing) once the text it holds passes
/// [`MAX_CONTENT_BYTES`].
#[derive(Default)]
pub struct AnswerAssembler {
    choices: BTreeMap<u32, AssembledChoice>,
    bytes: usize,
    overflowed: bool,
    completed: bool,
    usage: Option<Usage>,
}

#[derive(Default)]
struct AssembledChoice {
    content: String,
    refusal: Option<String>,
    annotations: Vec<crate::domain::inference::Annotation>,
    tool_calls: BTreeMap<u32, ToolCall>,
    finish_reason: Option<FinishReason>,
}

impl AnswerAssembler {
    pub fn push(&mut self, event: &ChatStreamEvent) {
        if self.overflowed {
            return;
        }
        match event {
            ChatStreamEvent::ChoiceDelta(delta) => {
                let choice = self.choices.entry(delta.choice_index).or_default();
                if let Some(text) = &delta.content_delta {
                    self.bytes = self.bytes.saturating_add(text.len());
                    choice.content.push_str(text);
                }
                if let Some(text) = &delta.refusal_delta {
                    self.bytes = self.bytes.saturating_add(text.len());
                    choice
                        .refusal
                        .get_or_insert_with(String::new)
                        .push_str(text);
                }
                choice.annotations.extend(delta.annotations.iter().cloned());
            }
            ChatStreamEvent::ToolCallDelta(delta) => {
                self.bytes = self.bytes.saturating_add(delta.arguments_delta.len());
                let call = self
                    .choices
                    .entry(delta.choice_index)
                    .or_default()
                    .tool_calls
                    .entry(delta.tool_call_index)
                    .or_insert_with(|| ToolCall {
                        id: None,
                        name: None,
                        arguments: String::new(),
                    });
                if delta.id.is_some() {
                    call.id.clone_from(&delta.id);
                }
                if delta.name.is_some() {
                    call.name.clone_from(&delta.name);
                }
                call.arguments.push_str(&delta.arguments_delta);
            }
            ChatStreamEvent::ChoiceFinished(finished) => {
                self.choices
                    .entry(finished.choice_index())
                    .or_default()
                    .finish_reason = Some(finished.finish_reason().clone());
            }
            ChatStreamEvent::Usage(usage) => self.usage = Some(usage.usage()),
            ChatStreamEvent::ResponseCompleted(completion) => {
                self.completed = true;
                if let Some(usage) = completion.usage() {
                    self.usage = Some(usage.usage());
                }
            }
            ChatStreamEvent::ResponseStarted(_) | ChatStreamEvent::SafetyAnnotation(_) => {}
        }
        if self.bytes > MAX_CONTENT_BYTES {
            self.overflowed = true;
            self.choices.clear();
        }
    }

    /// The choices and usage of a stream that completed within bounds.
    pub fn finish(self) -> Option<(Vec<ChatChoice>, OriginalUsage)> {
        if !self.completed || self.overflowed {
            return None;
        }
        let usage = OriginalUsage::of(self.usage.as_ref());
        let choices = self
            .choices
            .into_iter()
            .map(|(index, choice)| ChatChoice {
                index,
                message: ChatMessage::text(ChatRole::Assistant, choice.content),
                finish_reason: choice.finish_reason,
                tool_calls: choice.tool_calls.into_values().collect(),
                refusal: choice.refusal,
                safety: Vec::new(),
                annotations: choice.annotations,
            })
            .collect();
        Some((choices, usage))
    }
}

/// What binds an entry's sealed answer to its organization and entry.
pub fn content_aad(organization_id: OrganizationId, entry_id: Uuid) -> Vec<u8> {
    [
        CONTENT_AAD_CONTEXT,
        &organization_id.0.to_string(),
        &entry_id.to_string(),
    ]
    .join("\0")
    .into_bytes()
}

/// An entry as the admin API lists it: never its content.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CacheEntryView {
    pub id: Uuid,
    pub alias: String,
    pub release_id: Uuid,
    /// `organization`, `service_account` or `end_user`.
    pub scope: String,
    pub service_account_id: Option<Uuid>,
    pub semantic: bool,
    pub content_bytes: i64,
    /// The request id of the request whose answer this is.
    pub source_request_id: Uuid,
    pub hits: i64,
    pub last_hit_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub deleted_reason: Option<String>,
}

/// The scope a stored partition names.
pub fn partition_scope(partition: &str) -> &'static str {
    if partition == "org" {
        "organization"
    } else if partition.contains(":eu:") {
        "end_user"
    } else {
        "service_account"
    }
}

/// A hit as the response and the trace show it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CacheHitView {
    #[serde(rename = "match")]
    pub matched: CacheMatch,
    pub similarity: Option<f32>,
    pub entry_id: Uuid,
    pub original_usage: OriginalUsage,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::identity::TeamId;

    fn setting(alias: &str, mode: CacheMode) -> AliasCacheSetting {
        AliasCacheSetting {
            alias: alias.into(),
            mode,
            similarity_threshold: DEFAULT_SIMILARITY_THRESHOLD,
            ttl_seconds: DEFAULT_TTL_SECONDS,
            scope: CacheScope::Organization,
            sampled_requests: false,
        }
    }

    fn input(aliases: Vec<AliasCacheSetting>) -> CachePolicyInput {
        CachePolicyInput {
            enabled: true,
            embedding_alias: Some("embed".into()),
            aliases,
        }
    }

    fn request(texts: &[&str]) -> ChatRequest {
        ChatRequest {
            messages: texts
                .iter()
                .enumerate()
                .map(|(i, text)| {
                    ChatMessage::text(
                        if i % 2 == 0 {
                            ChatRole::User
                        } else {
                            ChatRole::Assistant
                        },
                        *text,
                    )
                })
                .collect(),
            temperature: Some(0.0),
            ..ChatRequest::default()
        }
    }

    fn identity(end_user: Option<&str>) -> VerifiedIdentity {
        VerifiedIdentity {
            admission_constraints: None,
            model_access: Default::default(),
            organization_id: OrganizationId::new(),
            service_account_id: ServiceAccountId(Uuid::new_v4()),
            team_id: Some(TeamId(Uuid::new_v4())),
            api_key_id: None,
            scopes: Vec::new(),
            end_user: end_user.map(str::to_owned),
            idempotency: Default::default(),
        }
    }

    #[test]
    fn defaults_are_exact_organization_wide_for_a_day_at_095() {
        let parsed: CachePolicyInput = serde_json::from_value(serde_json::json!({
            "enabled": true, "aliases": [{"alias": "support"}]
        }))
        .unwrap();
        let alias = &parsed.aliases[0];
        assert_eq!(alias.mode, CacheMode::Exact);
        assert_eq!(alias.scope, CacheScope::Organization);
        assert_eq!(alias.ttl_seconds, 86_400);
        assert!((alias.similarity_threshold - 0.95).abs() < f32::EPSILON);
        assert!(!alias.sampled_requests);
        assert!(!CachePolicyView::unset().enabled);
        assert!(
            serde_json::from_value::<CachePolicyInput>(serde_json::json!({
                "enabled": true, "surprise": 1
            }))
            .is_err()
        );
    }

    #[test]
    fn validation_bounds_every_setting() {
        let mut low = setting("a", CacheMode::Semantic);
        low.similarity_threshold = 0.79;
        assert_eq!(
            input(vec![low]).validate(),
            Err(CachePolicyError::Threshold)
        );
        let mut nan = setting("a", CacheMode::Semantic);
        nan.similarity_threshold = f32::NAN;
        assert_eq!(
            input(vec![nan]).validate(),
            Err(CachePolicyError::Threshold)
        );
        for ttl in [59, MAX_TTL_SECONDS + 1] {
            let mut short = setting("a", CacheMode::Exact);
            short.ttl_seconds = ttl;
            assert_eq!(input(vec![short]).validate(), Err(CachePolicyError::Ttl));
        }
        assert_eq!(
            input(vec![
                setting("a", CacheMode::Exact),
                setting("a", CacheMode::Exact)
            ])
            .validate(),
            Err(CachePolicyError::DuplicateAlias)
        );
        assert_eq!(
            input(vec![setting(" a", CacheMode::Exact)]).validate(),
            Err(CachePolicyError::AliasName)
        );
        let mut without = input(vec![setting("a", CacheMode::Semantic)]);
        without.embedding_alias = None;
        assert_eq!(
            without.validate(),
            Err(CachePolicyError::EmbeddingAliasRequired)
        );
        let many = (0..=MAX_ALIASES)
            .map(|i| setting(&format!("a{i}"), CacheMode::Exact))
            .collect();
        assert_eq!(
            input(many).validate(),
            Err(CachePolicyError::TooManyAliases)
        );
        let sorted = input(vec![
            setting("b", CacheMode::Exact),
            setting("a", CacheMode::Exact),
        ])
        .validate()
        .unwrap();
        assert_eq!(sorted.aliases[0].alias, "a");
    }

    #[test]
    fn settings_apply_only_while_enabled_and_removals_invalidate() {
        let mut view = CachePolicyView::unset();
        view.aliases = vec![
            setting("a", CacheMode::Exact),
            setting("b", CacheMode::Exact),
        ];
        assert!(view.setting("a").is_none());
        view.enabled = true;
        assert!(view.setting("a").is_some());
        assert!(view.setting("c").is_none());
        let next = input(vec![setting("b", CacheMode::Semantic)]);
        assert_eq!(view.invalidated_by(&next), Some(vec!["a".to_owned()]));
        let off = CachePolicyInput {
            enabled: false,
            ..next
        };
        assert_eq!(view.invalidated_by(&off), None);
    }

    #[test]
    fn only_text_turns_at_temperature_zero_are_cacheable_by_default() {
        let exact = setting("a", CacheMode::Exact);
        assert_eq!(cacheable(&request(&["hi"]), &exact), Ok(()));
        let mut sampled = request(&["hi"]);
        sampled.temperature = None;
        assert_eq!(cacheable(&sampled, &exact), Err(Uncacheable::Sampled));
        let mut allowed = exact.clone();
        allowed.sampled_requests = true;
        assert_eq!(cacheable(&sampled, &allowed), Ok(()));
        let mut tool = request(&["hi"]);
        tool.messages.push(ChatMessage {
            role: ChatRole::Tool,
            tool_call_id: Some("call".into()),
            ..ChatMessage::text(ChatRole::Tool, "{}")
        });
        assert_eq!(cacheable(&tool, &exact), Err(Uncacheable::ToolTurn));
        assert_eq!(
            cacheable(&ChatRequest::default(), &exact),
            Err(Uncacheable::Empty)
        );
    }

    #[test]
    fn partitions_never_mix_service_accounts_or_end_users() {
        let a = identity(Some("alice"));
        let mut b = a.clone();
        b.end_user = Some("bob".into());
        assert_eq!(partition(CacheScope::Organization, &a), "org");
        assert_eq!(
            partition(CacheScope::ServiceAccount, &a),
            partition(CacheScope::ServiceAccount, &b)
        );
        assert_ne!(
            partition(CacheScope::EndUser, &a),
            partition(CacheScope::EndUser, &b)
        );
        assert!(!partition(CacheScope::EndUser, &a).contains("alice"));
        let other = identity(Some("alice"));
        assert_ne!(
            partition(CacheScope::ServiceAccount, &a),
            partition(CacheScope::ServiceAccount, &other)
        );
        let mut none = a.clone();
        none.end_user = None;
        assert_eq!(
            partition(CacheScope::EndUser, &none),
            partition(CacheScope::ServiceAccount, &a)
        );
        assert_eq!(
            partition_scope(&partition(CacheScope::EndUser, &a)),
            "end_user"
        );
        assert_eq!(
            partition_scope(&partition(CacheScope::ServiceAccount, &a)),
            "service_account"
        );
        assert_eq!(partition_scope("org"), "organization");
    }

    #[test]
    fn keys_cover_everything_and_the_prefix_leaves_out_only_the_last_text() {
        let key = derive_key(&[7; 32]);
        let release = Some(Uuid::new_v4());
        let base = keys(&key, "a", release, "org", &request(&["q1", "a1", "q2"]));
        assert_eq!(
            base,
            keys(&key, "a", release, "org", &request(&["q1", "a1", "q2"]))
        );
        let reworded = keys(&key, "a", release, "org", &request(&["q1", "a1", "Q2?"]));
        assert_ne!(base.exact, reworded.exact);
        assert_eq!(base.prefix, reworded.prefix);
        let earlier = keys(&key, "a", release, "org", &request(&["Q1", "a1", "q2"]));
        assert_ne!(base.prefix, earlier.prefix);
        for other in [
            keys(&key, "b", release, "org", &request(&["q1", "a1", "q2"])),
            keys(
                &key,
                "a",
                Some(Uuid::new_v4()),
                "org",
                &request(&["q1", "a1", "q2"]),
            ),
            keys(&key, "a", release, "sa:x", &request(&["q1", "a1", "q2"])),
            keys(
                &derive_key(&[8; 32]),
                "a",
                release,
                "org",
                &request(&["q1", "a1", "q2"]),
            ),
        ] {
            assert_ne!(base.exact, other.exact);
            assert_ne!(base.prefix, other.prefix);
        }
        let mut warmer = request(&["q1", "a1", "q2"]);
        warmer.temperature = Some(0.5);
        assert_ne!(base.exact, keys(&key, "a", release, "org", &warmer).exact);
    }

    #[test]
    fn cosine_is_bounded_and_refuses_mismatched_vectors() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]).unwrap() - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).unwrap().abs() < 1e-6);
        assert!((cosine(&[1.0, 0.0], &[-1.0, 0.0]).unwrap() + 1.0).abs() < 1e-6);
        assert_eq!(cosine(&[1.0], &[1.0, 0.0]), None);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 0.0]), None);
        assert_eq!(cosine(&[], &[]), None);
    }

    fn choice(index: u32, text: &str, reason: &str) -> ChatChoice {
        ChatChoice {
            index,
            message: ChatMessage::text(ChatRole::Assistant, text),
            finish_reason: Some(FinishReason::new(reason)),
            tool_calls: Vec::new(),
            refusal: None,
            safety: Vec::new(),
            annotations: Vec::new(),
        }
    }

    #[test]
    fn only_finished_answers_within_bounds_are_kept() {
        let usage = OriginalUsage::default();
        assert!(CachedAnswer::storable(vec![choice(0, "ok", "stop")], usage).is_some());
        assert!(CachedAnswer::storable(vec![choice(0, "ok", "tool_calls")], usage).is_some());
        assert!(CachedAnswer::storable(vec![choice(0, "cut", "length")], usage).is_none());
        assert!(CachedAnswer::storable(Vec::new(), usage).is_none());
        let big = "x".repeat(MAX_CONTENT_BYTES);
        assert!(CachedAnswer::storable(vec![choice(0, &big, "stop")], usage).is_none());
    }

    #[test]
    fn a_replayed_answer_assembles_back_to_itself_with_zero_usage() {
        let mut first = choice(0, "Paris.", "stop");
        first.tool_calls = vec![ToolCall {
            id: Some("call_1".into()),
            name: Some("lookup".into()),
            arguments: "{\"city\":\"Paris\"}".into(),
        }];
        let usage = OriginalUsage {
            input_tokens: Some(12),
            output_tokens: Some(3),
        };
        let (answer, _) =
            CachedAnswer::storable(vec![first, choice(1, "Lyon.", "stop")], usage).unwrap();
        let events = answer.replay("support");
        assert!(matches!(
            events.first(),
            Some(ChatStreamEvent::ResponseStarted(_))
        ));
        let Some(ChatStreamEvent::ResponseCompleted(done)) = events.last() else {
            panic!("ends completed")
        };
        let zero = done.usage().unwrap().usage();
        assert_eq!(zero.input_tokens().and_then(|c| c.value()), Some(0));
        assert_eq!(zero.output_tokens().and_then(|c| c.value()), Some(0));
        let mut assembler = AnswerAssembler::default();
        for event in &events {
            assembler.push(event);
        }
        let (choices, _) = assembler.finish().unwrap();
        assert_eq!(choices, answer.choices);
    }

    #[test]
    fn an_unfinished_or_oversized_stream_keeps_nothing() {
        let mut open = AnswerAssembler::default();
        open.push(&ChatStreamEvent::ChoiceDelta(StreamChoiceDelta {
            choice_index: 0,
            content_delta: Some("partial".into()),
            refusal_delta: None,
            reasoning_delta: None,
            annotations: Vec::new(),
        }));
        assert!(open.finish().is_none());
        let (answer, _) =
            CachedAnswer::storable(vec![choice(0, "ok", "stop")], OriginalUsage::default())
                .unwrap();
        let mut big = AnswerAssembler::default();
        big.push(&ChatStreamEvent::ChoiceDelta(StreamChoiceDelta {
            choice_index: 0,
            content_delta: Some("x".repeat(MAX_CONTENT_BYTES + 1)),
            refusal_delta: None,
            reasoning_delta: None,
            annotations: Vec::new(),
        }));
        for event in answer.replay("m") {
            big.push(&event);
        }
        assert!(big.finish().is_none());
    }

    #[test]
    fn content_is_bound_to_its_organization_and_entry() {
        let (org, entry) = (OrganizationId::new(), Uuid::new_v4());
        assert_ne!(content_aad(org, entry), content_aad(org, Uuid::new_v4()));
        assert_ne!(
            content_aad(org, entry),
            content_aad(OrganizationId::new(), entry)
        );
    }
}
