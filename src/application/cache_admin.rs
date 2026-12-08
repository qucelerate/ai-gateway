// Response cache administration (D-045): read and set which aliases an
// organization caches and how, list its cached entries (never their
// content), mark one wrong, and invalidate them.
//
// Reading needs `tracing_read` (every org-wide role) and writing
// `tracing_write` (owner and admin): a cache holds answers, which are
// content, as traces do. Every write runs through the admin mutation
// coordinator and is idempotent, versioned and audited
// (`cache_policy.set`, `cache.invalidate`, `cache_entry.delete`). Entries
// are never deleted: ending one marks it and clears its sealed answer.

use uuid::Uuid;

use crate::application::admin_identities::{MutationOutcome, deterministic_target_id};
use crate::domain::{
    admin::{
        AdminIdempotencyKey, AdminOperation, AdminPermission, AdminScope, IdempotencyResultMetadata,
    },
    audit::{AuditAction, AuditSnapshot, AuditTargetResource},
    identity::{OrganizationId, UserAccountId},
    semantic_cache::{CacheEntryView, CachePolicyError, CachePolicyInput, CachePolicyView},
    version::{IfMatch, ResourceVersion, VersionConflict},
};
use crate::persistence::{
    admin::{AdminMutationRequest, AdminStore, AdminStoreError, MutationStart},
    semantic_cache::{AliasSummary, DeletedReason, EntryFilter, SemanticCacheStore},
};

pub const ROUTE_CACHE_POLICY: &str = "/api/admin/v1/organizations/{org}/cache-policy";
pub const ROUTE_CACHE_ENTRIES: &str = "/api/admin/v1/organizations/{org}/cache-entries";
pub const ROUTE_CACHE_ENTRY: &str = "/api/admin/v1/organizations/{org}/cache-entries/{entry}";
pub const ROUTE_CACHE_INVALIDATIONS: &str = "/api/admin/v1/organizations/{org}/cache-invalidations";
pub const DEFAULT_PAGE_SIZE: u32 = 50;
pub const MAX_PAGE_SIZE: u32 = 200;

#[derive(Debug)]
pub enum CacheAdminError {
    Forbidden,
    NotFound,
    Invalid(CachePolicyError),
    VersionConflict(VersionConflict),
    IdempotencyConflict,
    IdempotencyInProgress,
    Store(String),
    Admin(AdminStoreError),
}

impl From<sqlx::Error> for CacheAdminError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(format!("{error:?}"))
    }
}

#[derive(Clone, Debug)]
pub struct CachePolicyWrite {
    pub policy: CachePolicyView,
    pub created: bool,
}

/// A page of entries, with each alias's totals.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq)]
pub struct CacheEntryPage {
    pub items: Vec<CacheEntryView>,
    pub aliases: Vec<AliasSummary>,
    /// The entry to list after for the next page; `null` on the last.
    pub next_before: Option<Uuid>,
}

/// What an invalidation or a mark ended.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
pub struct CacheInvalidation {
    /// The alias whose entries ended; `null` for all of them.
    pub alias: Option<String>,
    pub invalidated: u64,
    pub version: u64,
}

#[derive(Clone)]
pub struct CacheAdminService {
    admin: AdminStore,
    store: SemanticCacheStore,
}

impl CacheAdminService {
    pub fn new(admin: AdminStore, store: SemanticCacheStore) -> Self {
        Self { admin, store }
    }

    async fn authorize(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        permission: AdminPermission,
    ) -> Result<(), CacheAdminError> {
        let context = self
            .admin
            .authorization_context(actor, organization_id)
            .await
            .map_err(map_admin_error)?;
        if context.allows(permission, AdminScope::Organization(organization_id)) {
            Ok(())
        } else {
            Err(CacheAdminError::Forbidden)
        }
    }

    /// The organization's policy; one never set caches nothing.
    pub async fn policy(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
    ) -> Result<CachePolicyView, CacheAdminError> {
        self.authorize(actor, organization_id, AdminPermission::TracingRead)
            .await?;
        Ok(self.store.policy(organization_id).await?)
    }

    /// The organization's entries, newest first, without their content.
    pub async fn entries(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        alias: Option<String>,
        include_deleted: bool,
        page_size: u32,
        before: Option<Uuid>,
    ) -> Result<CacheEntryPage, CacheAdminError> {
        self.authorize(actor, organization_id, AdminPermission::TracingRead)
            .await?;
        let limit = i64::from(page_size.clamp(1, MAX_PAGE_SIZE));
        let mut items = self
            .store
            .list(
                organization_id,
                &EntryFilter {
                    alias,
                    include_deleted,
                    before,
                    limit: limit + 1,
                },
            )
            .await?;
        let next_before = if items.len() as i64 > limit {
            items.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
            items.last().map(|entry| entry.id)
        } else {
            None
        };
        Ok(CacheEntryPage {
            items,
            aliases: self.store.summary(organization_id).await?,
            next_before,
        })
    }

    /// Replace the policy. Turning the cache off ends every live entry, and
    /// removing an alias ends its entries, in the same commit: no process
    /// serves another hit from them, whatever policy it last read.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_policy(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        input: CachePolicyInput,
        if_match: IfMatch,
        idempotency_key: AdminIdempotencyKey,
        request_id: Uuid,
    ) -> Result<MutationOutcome<CachePolicyWrite>, CacheAdminError> {
        let input = input.validate().map_err(CacheAdminError::Invalid)?;
        let target_id = policy_id(organization_id);
        let request = AdminMutationRequest {
            actor_id: actor,
            organization_id,
            scope: AdminScope::Organization(organization_id),
            permission: AdminPermission::TracingWrite,
            route: ROUTE_CACHE_POLICY.into(),
            method: "PUT".into(),
            operation: operation("cache_policy.set"),
            idempotency_key,
            target_id,
            parent_id: None,
            target: AuditTargetResource::CachePolicy,
            audit_action: audit_action("cache_policy.set"),
            if_match,
            request_id,
            body: serde_json::json!({
                "enabled": input.enabled,
                "embedding_alias": input.embedding_alias,
                "aliases": input.aliases,
            }),
        };
        match self
            .admin
            .coordinator()
            .begin(request)
            .await
            .map_err(map_admin_error)?
        {
            MutationStart::Replay(record) => {
                let snapshot = record
                    .response_metadata
                    .and_then(|metadata| metadata.snapshot)
                    .ok_or(CacheAdminError::NotFound)?;
                let policy = serde_json::from_value(snapshot).map_err(|_| {
                    CacheAdminError::Store("recorded response snapshot is invalid".into())
                })?;
                Ok(MutationOutcome {
                    item: CachePolicyWrite {
                        policy,
                        created: false,
                    },
                    replayed: true,
                })
            }
            MutationStart::New(mut mutation) => {
                let tx = mutation.transaction();
                let before = SemanticCacheStore::view(tx, organization_id).await?;
                let existed = before.is_some();
                let ended = before
                    .unwrap_or_else(CachePolicyView::unset)
                    .invalidated_by(&input);
                match ended {
                    None => {
                        SemanticCacheStore::invalidate(
                            tx,
                            organization_id,
                            None,
                            DeletedReason::Policy,
                            Some(actor),
                        )
                        .await?;
                    }
                    Some(aliases) if !aliases.is_empty() => {
                        SemanticCacheStore::invalidate(
                            tx,
                            organization_id,
                            Some(&aliases),
                            DeletedReason::Policy,
                            Some(actor),
                        )
                        .await?;
                    }
                    Some(_) => {}
                }
                let created =
                    SemanticCacheStore::upsert(tx, organization_id, target_id, &input, actor)
                        .await?;
                let stored = SemanticCacheStore::view(tx, organization_id)
                    .await?
                    .ok_or(CacheAdminError::NotFound)?;
                let next = mutation.next_version();
                let policy = CachePolicyView {
                    version: next.get(),
                    ..stored
                };
                let snapshot = serde_json::to_value(&policy).map_err(|_| {
                    CacheAdminError::Store("response snapshot is not serializable".into())
                })?;
                mutation
                    .commit(
                        existed.then(|| AuditSnapshot {
                            version: previous(next),
                            ..Default::default()
                        }),
                        Some(AuditSnapshot {
                            version: Some(next.get()),
                            ..Default::default()
                        }),
                        Some(IdempotencyResultMetadata {
                            resource_id: target_id,
                            version: Some(next.get()),
                            secret_unavailable_on_replay: false,
                            snapshot: Some(snapshot),
                        }),
                    )
                    .await
                    .map_err(map_admin_error)?;
                Ok(MutationOutcome {
                    item: CachePolicyWrite { policy, created },
                    replayed: false,
                })
            }
        }
    }

    /// Ends every live entry of the organization, or of `alias`.
    pub async fn invalidate(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        alias: Option<String>,
        idempotency_key: AdminIdempotencyKey,
        request_id: Uuid,
    ) -> Result<MutationOutcome<CacheInvalidation>, CacheAdminError> {
        let body = serde_json::json!({ "alias": alias });
        self.entries_mutation(
            actor,
            organization_id,
            "cache.invalidate",
            ROUTE_CACHE_INVALIDATIONS,
            "POST",
            body,
            idempotency_key,
            request_id,
            |tx| {
                let alias = alias.clone();
                Box::pin(async move {
                    let aliases = alias.clone().map(|alias| vec![alias]);
                    let ended = SemanticCacheStore::invalidate(
                        tx,
                        organization_id,
                        aliases.as_deref(),
                        DeletedReason::Invalidated,
                        Some(actor),
                    )
                    .await?;
                    Ok((alias, ended))
                })
            },
        )
        .await
    }

    /// Marks one entry wrong: it ends and its answer is cleared. Not found
    /// when the organization has no such entry; an entry already ended is
    /// left as it is (0 invalidated).
    pub async fn mark_wrong(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        entry_id: Uuid,
        idempotency_key: AdminIdempotencyKey,
        request_id: Uuid,
    ) -> Result<MutationOutcome<CacheInvalidation>, CacheAdminError> {
        let body = serde_json::json!({ "entry_id": entry_id });
        self.entries_mutation(
            actor,
            organization_id,
            "cache_entry.delete",
            ROUTE_CACHE_ENTRY,
            "DELETE",
            body,
            idempotency_key,
            request_id,
            |tx| {
                Box::pin(async move {
                    match SemanticCacheStore::mark_wrong(tx, organization_id, entry_id, actor)
                        .await?
                    {
                        None => Err(CacheAdminError::NotFound),
                        Some(ended) => Ok((None, u64::from(ended))),
                    }
                })
            },
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn entries_mutation<F>(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        name: &str,
        route: &str,
        method: &str,
        body: serde_json::Value,
        idempotency_key: AdminIdempotencyKey,
        request_id: Uuid,
        change: F,
    ) -> Result<MutationOutcome<CacheInvalidation>, CacheAdminError>
    where
        F: for<'t> FnOnce(
            &'t mut sqlx::PgConnection,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<(Option<String>, u64), CacheAdminError>>
                    + Send
                    + 't,
            >,
        >,
    {
        let target_id = entries_id(organization_id);
        let request = AdminMutationRequest {
            actor_id: actor,
            organization_id,
            scope: AdminScope::Organization(organization_id),
            permission: AdminPermission::TracingWrite,
            route: route.into(),
            method: method.into(),
            operation: operation(name),
            idempotency_key,
            target_id,
            parent_id: None,
            target: AuditTargetResource::CacheEntries,
            audit_action: audit_action(name),
            if_match: IfMatch::Any,
            request_id,
            body,
        };
        match self
            .admin
            .coordinator()
            .begin(request)
            .await
            .map_err(map_admin_error)?
        {
            MutationStart::Replay(record) => {
                let snapshot = record
                    .response_metadata
                    .and_then(|metadata| metadata.snapshot)
                    .ok_or(CacheAdminError::NotFound)?;
                let item = serde_json::from_value(snapshot).map_err(|_| {
                    CacheAdminError::Store("recorded response snapshot is invalid".into())
                })?;
                Ok(MutationOutcome {
                    item,
                    replayed: true,
                })
            }
            MutationStart::New(mut mutation) => {
                let (alias, invalidated) = change(&mut **mutation.transaction()).await?;
                let next = mutation.next_version();
                let item = CacheInvalidation {
                    alias,
                    invalidated,
                    version: next.get(),
                };
                let snapshot = serde_json::to_value(&item).map_err(|_| {
                    CacheAdminError::Store("response snapshot is not serializable".into())
                })?;
                mutation
                    .commit(
                        previous(next).map(|version| AuditSnapshot {
                            version: Some(version),
                            ..Default::default()
                        }),
                        Some(AuditSnapshot {
                            version: Some(next.get()),
                            ..Default::default()
                        }),
                        Some(IdempotencyResultMetadata {
                            resource_id: target_id,
                            version: Some(next.get()),
                            secret_unavailable_on_replay: false,
                            snapshot: Some(snapshot),
                        }),
                    )
                    .await
                    .map_err(map_admin_error)?;
                Ok(MutationOutcome {
                    item,
                    replayed: false,
                })
            }
        }
    }
}

/// Stable per organization.
fn policy_id(organization_id: OrganizationId) -> Uuid {
    deterministic_target_id(&["cache_policy", &organization_id.0.to_string()])
}

/// The organization's entries as one versioned resource.
fn entries_id(organization_id: OrganizationId) -> Uuid {
    deterministic_target_id(&["cache_entries", &organization_id.0.to_string()])
}

fn previous(next: ResourceVersion) -> Option<u64> {
    next.get().checked_sub(1).filter(|version| *version > 0)
}

fn operation(value: &str) -> AdminOperation {
    AdminOperation::new(value).expect("operation constant is valid")
}

fn audit_action(value: &str) -> AuditAction {
    AuditAction::new(value).expect("audit action constant is valid")
}

fn map_admin_error(error: AdminStoreError) -> CacheAdminError {
    match error {
        AdminStoreError::Authorization(_) => CacheAdminError::Forbidden,
        AdminStoreError::ResourceNotFound => CacheAdminError::NotFound,
        AdminStoreError::VersionConflict(conflict) => CacheAdminError::VersionConflict(conflict),
        AdminStoreError::IdempotencyConflict => CacheAdminError::IdempotencyConflict,
        AdminStoreError::IdempotencyInProgress => CacheAdminError::IdempotencyInProgress,
        other => CacheAdminError::Admin(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openapi_contract_documents_every_route() {
        let contract: serde_json::Value =
            serde_json::from_str(include_str!("../../openapi/admin-cache-v1.json")).unwrap();
        let mut documented: Vec<&str> = contract["paths"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        documented.sort_unstable();
        let mut routes = [
            ROUTE_CACHE_POLICY,
            ROUTE_CACHE_ENTRIES,
            ROUTE_CACHE_ENTRY,
            ROUTE_CACHE_INVALIDATIONS,
        ];
        routes.sort_unstable();
        assert_eq!(documented, routes);
    }

    #[test]
    fn targets_are_stable_and_distinct_per_organization() {
        let (a, b) = (OrganizationId::new(), OrganizationId::new());
        assert_eq!(policy_id(a), policy_id(a));
        assert_ne!(policy_id(a), policy_id(b));
        assert_ne!(policy_id(a), entries_id(a));
    }
}
