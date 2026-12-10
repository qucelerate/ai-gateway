//! The response cache at request time (D-045).
//!
//! Before a chat request is admitted, the organization's cache policy (read
//! at most once a minute per organization and process, as tracing's) says
//! whether its alias is cached and how. The facade then looks for an exact
//! match and, for a semantic alias, the nearest entry of the same prefix,
//! and answers a hit through accounting at zero; a miss's answer is sealed
//! and written in the background once it has settled. The cache never fails
//! a request: anything it cannot read is a miss, anything it cannot write
//! is counted and dropped.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{
    domain::{
        credentials::CredentialCipher,
        identity::{OrganizationId, VerifiedIdentity},
        inference::{ChatChoice, ChatRequest},
        semantic_cache::{
            AliasCacheSetting, CacheKeys, CacheMatch, CacheMode, CachePolicyView, CachedAnswer,
            OriginalUsage, SEMANTIC_CANDIDATES, cacheable, content_aad, cosine, keys, partition,
            partition_scope, semantic_text,
        },
        trace_content::{new_content_key, open_content, seal_content},
    },
    persistence::semantic_cache::{CacheHitRecord, NewEntry, SealedEntry, SemanticCacheStore},
};

/// How long a process uses a policy it read.
pub const POLICY_TTL: Duration = Duration::from_secs(60);
/// Cache writes in flight per process.
pub const MAX_WRITES: usize = 64;

#[derive(Clone)]
pub struct SemanticCache {
    inner: Arc<Inner>,
}

struct Inner {
    store: SemanticCacheStore,
    cipher: Option<CredentialCipher>,
    policies: Mutex<HashMap<Uuid, (Instant, Arc<CachePolicyView>)>>,
    writes: Arc<Semaphore>,
}

/// How one request uses the cache: what it is found by, and how it is
/// stored on a miss.
#[derive(Clone, Debug)]
pub struct CachePlan {
    pub alias: String,
    pub setting: AliasCacheSetting,
    pub release_id: Uuid,
    pub partition: String,
    pub keys: CacheKeys,
    /// The alias that embeds the request and the text it embeds, for a
    /// semantic alias whose request ends with a user message.
    pub semantic: Option<(String, String)>,
}

/// An answer the cache found.
#[derive(Clone, Debug)]
pub struct CacheHit {
    pub entry_id: Uuid,
    pub answer: CachedAnswer,
    pub matched: CacheMatch,
    pub similarity: Option<f32>,
}

impl CacheHit {
    pub fn record(&self) -> CacheHitRecord {
        CacheHitRecord {
            entry_id: self.entry_id,
            matched: self.matched,
            similarity: self.similarity,
            original_usage: self.answer.original_usage,
        }
    }
}

fn count(result: &'static str) {
    crate::metrics::global().inc(&crate::metrics::CACHE_LOOKUPS, &[result]);
}

fn written(outcome: &'static str) {
    crate::metrics::global().inc(&crate::metrics::CACHE_WRITES, &[outcome]);
}

impl SemanticCache {
    /// A cache that seals answers with `cipher`; without one it stores
    /// nothing and serves no hits.
    pub fn new(store: SemanticCacheStore, cipher: Option<CredentialCipher>) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                cipher,
                policies: Mutex::new(HashMap::new()),
                writes: Arc::new(Semaphore::new(MAX_WRITES)),
            }),
        }
    }

    async fn policy(&self, organization_id: OrganizationId) -> Option<Arc<CachePolicyView>> {
        let now = Instant::now();
        if let Some((read, policy)) = self.lock_policies().get(&organization_id.0)
            && now.duration_since(*read) < POLICY_TTL
        {
            return Some(policy.clone());
        }
        match self.inner.store.serving_policy(organization_id).await {
            Ok(policy) => {
                let policy = Arc::new(policy);
                self.lock_policies()
                    .insert(organization_id.0, (now, policy.clone()));
                Some(policy)
            }
            Err(error) => {
                tracing::warn!(error = ?error, "cache policy unreadable; request not cached");
                count("error");
                None
            }
        }
    }

    fn lock_policies(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<Uuid, (Instant, Arc<CachePolicyView>)>> {
        self.inner
            .policies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// How `request` to `alias`, served from catalog release `release`,
    /// uses the cache: `None` when it does not (the alias is not cached,
    /// the request cannot be, there is no keyring, or the route has no
    /// catalog release to key by).
    pub async fn plan(
        &self,
        identity: &VerifiedIdentity,
        alias: &str,
        release: Option<Uuid>,
        request: &ChatRequest,
        key: &[u8; 32],
    ) -> Option<CachePlan> {
        self.inner.cipher.as_ref()?;
        let release_id = release?;
        let policy = self.policy(identity.organization_id).await?;
        let setting = policy.setting(alias)?.clone();
        cacheable(request, &setting).ok()?;
        let partition = partition(setting.scope, identity);
        let keys = keys(key, alias, Some(release_id), &partition, request);
        let semantic = match (setting.mode, &policy.embedding_alias) {
            (CacheMode::Semantic, Some(embedding_alias)) => {
                semantic_text(request).map(|text| (embedding_alias.clone(), text.to_owned()))
            }
            _ => None,
        };
        Some(CachePlan {
            alias: alias.to_owned(),
            setting,
            release_id,
            partition,
            keys,
            semantic,
        })
    }

    /// The entry `plan`'s request matches exactly, if any.
    pub async fn exact(&self, identity: &VerifiedIdentity, plan: &CachePlan) -> Option<CacheHit> {
        let started = Instant::now();
        let found = self
            .inner
            .store
            .find_exact(
                identity.organization_id,
                &plan.alias,
                &plan.partition,
                &plan.keys.exact,
            )
            .await;
        crate::metrics::global().observe(
            &crate::metrics::CACHE_LOOKUP_DURATION,
            &["exact"],
            started.elapsed(),
        );
        match found {
            Ok(Some(entry)) => {
                let answer = self.open(identity.organization_id, &entry)?;
                Some(CacheHit {
                    entry_id: entry.id,
                    answer,
                    matched: CacheMatch::Exact,
                    similarity: None,
                })
            }
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(error = ?error, "cache lookup failed");
                count("error");
                None
            }
        }
    }

    /// The nearest entry of `plan`'s prefix at or above its alias's
    /// threshold, compared with `vector`. `started` is when the semantic
    /// lookup began (before its embedding call).
    pub async fn semantic(
        &self,
        identity: &VerifiedIdentity,
        plan: &CachePlan,
        vector: &[f32],
        started: Instant,
    ) -> Option<CacheHit> {
        let (embedding_alias, _) = plan.semantic.as_ref()?;
        let candidates = self
            .inner
            .store
            .candidates(
                identity.organization_id,
                &plan.alias,
                &plan.partition,
                &plan.keys.prefix,
                embedding_alias,
                SEMANTIC_CANDIDATES,
            )
            .await;
        let best = match candidates {
            Ok(candidates) => candidates
                .into_iter()
                .filter_map(|candidate| {
                    cosine(vector, &candidate.embedding).map(|score| (candidate.id, score))
                })
                .filter(|(_, score)| *score >= plan.setting.similarity_threshold)
                .max_by(|a, b| a.1.total_cmp(&b.1)),
            Err(error) => {
                tracing::warn!(error = ?error, "cache candidates unreadable");
                count("error");
                None
            }
        };
        let hit = match best {
            Some((entry_id, similarity)) => {
                match self
                    .inner
                    .store
                    .sealed(identity.organization_id, entry_id)
                    .await
                {
                    Ok(Some(entry)) => {
                        self.open(identity.organization_id, &entry)
                            .map(|answer| CacheHit {
                                entry_id,
                                answer,
                                matched: CacheMatch::Semantic,
                                similarity: Some(similarity),
                            })
                    }
                    // Ended since it was compared.
                    Ok(None) => None,
                    Err(error) => {
                        tracing::warn!(error = ?error, "cache entry unreadable");
                        count("error");
                        None
                    }
                }
            }
            None => None,
        };
        crate::metrics::global().observe(
            &crate::metrics::CACHE_LOOKUP_DURATION,
            &["semantic"],
            started.elapsed(),
        );
        hit
    }

    /// Counts a lookup's result: a hit's match, or a miss.
    pub fn counted(hit: Option<&CacheHit>) {
        count(hit.map_or("miss", |hit| hit.matched.as_str()));
    }

    fn open(&self, organization_id: OrganizationId, entry: &SealedEntry) -> Option<CachedAnswer> {
        let cipher = self.inner.cipher.as_ref()?;
        let opened = cipher
            .open_cache_content_key(organization_id, entry.id, &entry.key_id, &entry.sealed_key)
            .and_then(|key| {
                open_content(
                    &key,
                    &content_aad(organization_id, entry.id),
                    &entry.sealed_content,
                )
                .map_err(|_| crate::domain::credentials::CredentialError::Decryption)
            });
        match opened
            .ok()
            .and_then(|plain| serde_json::from_slice(&plain).ok())
        {
            Some(answer) => Some(answer),
            None => {
                tracing::warn!(entry_id = %entry.id, "cache entry could not be opened");
                count("error");
                None
            }
        }
    }

    /// Stores the answer to `plan`'s request in the background, when it may
    /// be kept: `vector` is its last user message's embedding, for a
    /// semantic alias. Never waits; beyond [`MAX_WRITES`] in flight the
    /// answer is dropped.
    pub fn store(
        &self,
        identity: &VerifiedIdentity,
        plan: CachePlan,
        vector: Option<Vec<f32>>,
        choices: Vec<ChatChoice>,
        usage: OriginalUsage,
        request_id: Uuid,
    ) {
        let Some((answer, bytes)) = CachedAnswer::storable(choices, usage) else {
            written("skipped");
            return;
        };
        let Ok(permit) = self.inner.writes.clone().try_acquire_owned() else {
            written("dropped");
            return;
        };
        let cache = self.clone();
        let organization_id = identity.organization_id;
        let service_account_id = identity.service_account_id.0;
        // An end user's own entry is not written once they are revoked
        // (D-046): the store checks, under the lock a revocation takes.
        let end_user = identity
            .end_user
            .clone()
            .filter(|_| partition_scope(&plan.partition) == "end_user");
        tokio::spawn(async move {
            let _permit = permit;
            drop(answer);
            let outcome = cache
                .write(
                    organization_id,
                    service_account_id,
                    end_user,
                    plan,
                    vector,
                    bytes,
                    request_id,
                )
                .await;
            written(outcome);
        });
    }

    async fn write(
        &self,
        organization_id: OrganizationId,
        service_account_id: Uuid,
        end_user: Option<String>,
        plan: CachePlan,
        vector: Option<Vec<f32>>,
        bytes: Vec<u8>,
        request_id: Uuid,
    ) -> &'static str {
        let Some(cipher) = &self.inner.cipher else {
            return "skipped";
        };
        let plaintext = zeroize::Zeroizing::new(bytes);
        let entry_id = Uuid::new_v4();
        let key = new_content_key();
        let Ok(sealed_content) =
            seal_content(&key, &content_aad(organization_id, entry_id), &plaintext)
        else {
            return "failed";
        };
        let Ok(sealed_key) = cipher.seal_cache_content_key(organization_id, entry_id, &key) else {
            return "failed";
        };
        let embedding = match (plan.semantic, vector) {
            (Some((alias, _)), Some(vector)) if !vector.is_empty() => Some((alias, vector)),
            _ => None,
        };
        let entry = NewEntry {
            id: entry_id,
            organization_id,
            alias: plan.alias,
            release_id: plan.release_id,
            partition: plan.partition,
            exact_key: plan.keys.exact,
            prefix_key: plan.keys.prefix,
            embedding,
            sealed_content,
            key_id: sealed_key.key_id,
            sealed_key: sealed_key.ciphertext,
            content_bytes: plaintext.len(),
            service_account_id: Some(service_account_id),
            end_user,
            source_request_id: request_id,
            ttl_seconds: plan.setting.ttl_seconds,
        };
        // The store writes it only while the policy still caches its alias.
        match self.inner.store.insert(&entry).await {
            Ok(true) => "stored",
            Ok(false) => "skipped",
            Err(error) => {
                tracing::warn!(error = ?error, "cache entry not written");
                "failed"
            }
        }
    }
}
