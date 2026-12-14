// Model access admin application service (D-056): list, read, set and
// delete the allowed-alias lists of an organization's teams, service
// accounts, API keys and users.
//
// Reads need `budget_read`; writes need `budget_write` (owner and admin
// only) at organization scope, as budgets do: a list limits what an
// identity may use, like its budget, and a team admin must not widen their
// own team's. Writes run through the admin mutation coordinator, so each is
// idempotent, versioned and audited (`model_access.set`,
// `model_access.deleted`) in the same transaction as the change. Requests
// read the lists live when their key is verified, so a change applies to
// the next request.

use uuid::Uuid;

use crate::application::admin_identities::{MutationOutcome, deterministic_target_id};
use crate::domain::{
    admin::{
        AdminIdempotencyKey, AdminOperation, AdminPermission, AdminScope, IdempotencyResultMetadata,
    },
    audit::{AuditAction, AuditSnapshot, AuditTargetResource},
    identity::{OrganizationId, UserAccountId},
    model_access::{ModelAccessError, ModelAccessInput, ModelAccessScope, ModelAccessView},
    pagination::{CursorClaims, Page, PageRequest, PaginationError, SignedCursorCodec},
    version::{IfMatch, ResourceVersion, VersionConflict},
};
use crate::persistence::{
    admin::{AdminMutationRequest, AdminStore, AdminStoreError, MutationStart},
    model_access::ModelAccessStore,
};

pub const ROUTE_MODEL_ACCESS: &str = "/api/admin/v1/organizations/{org}/model-access";
pub const ROUTE_TEAM_MODEL_ACCESS: &str =
    "/api/admin/v1/organizations/{org}/model-access/teams/{team_id}";
pub const ROUTE_SERVICE_ACCOUNT_MODEL_ACCESS: &str =
    "/api/admin/v1/organizations/{org}/model-access/service-accounts/{service_account_id}";
pub const ROUTE_API_KEY_MODEL_ACCESS: &str =
    "/api/admin/v1/organizations/{org}/model-access/api-keys/{api_key_id}";
pub const ROUTE_USER_MODEL_ACCESS: &str =
    "/api/admin/v1/organizations/{org}/model-access/users/{user_id}";

const COLLECTION: &str = "model_access";
const ORDER_ID: &str = "id";

#[derive(Debug)]
pub enum ModelAccessAdminError {
    /// Auth crypto is unavailable, so page tokens cannot be signed.
    AuthenticationUnavailable,
    Forbidden,
    NotFound,
    Invalid(ModelAccessError),
    Pagination(PaginationError),
    VersionConflict(VersionConflict),
    IdempotencyConflict,
    IdempotencyInProgress,
    Store(String),
    Admin(AdminStoreError),
}

impl From<sqlx::Error> for ModelAccessAdminError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(format!("{error:?}"))
    }
}

#[derive(Clone, Debug)]
pub struct ModelAccessWrite {
    pub list: ModelAccessView,
    pub created: bool,
}

#[derive(Clone)]
pub struct ModelAccessAdminService {
    admin: AdminStore,
    store: ModelAccessStore,
    codec: Option<SignedCursorCodec>,
}

impl ModelAccessAdminService {
    pub fn new(
        admin: AdminStore,
        store: ModelAccessStore,
        codec: Option<SignedCursorCodec>,
    ) -> Self {
        Self {
            admin,
            store,
            codec,
        }
    }

    async fn authorize(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        permission: AdminPermission,
    ) -> Result<(), ModelAccessAdminError> {
        let context = self
            .admin
            .authorization_context(actor, organization_id)
            .await
            .map_err(map_admin_error)?;
        if !context.allows(permission, AdminScope::Organization(organization_id)) {
            return Err(ModelAccessAdminError::Forbidden);
        }
        Ok(())
    }

    /// Every list the organization has set, by id.
    pub async fn list(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        page: &PageRequest,
    ) -> Result<Page<ModelAccessView>, ModelAccessAdminError> {
        let scope = AdminScope::Organization(organization_id);
        self.authorize(actor, organization_id, AdminPermission::BudgetRead)
            .await?;
        let codec = self
            .codec
            .as_ref()
            .ok_or(ModelAccessAdminError::AuthenticationUnavailable)?;
        let after = match page.page_token.as_deref() {
            Some(token) => {
                let claims = codec
                    .decode_and_validate(token, actor, scope, COLLECTION, "", ORDER_ID)
                    .map_err(ModelAccessAdminError::Pagination)?;
                // Only a validly signed token gets here, so a bad keyset is
                // a server-side inconsistency.
                Some(Uuid::parse_str(&claims.last_keyset).map_err(|_| {
                    ModelAccessAdminError::Store("model access page keyset is invalid".into())
                })?)
            }
            None => None,
        };
        let (items, has_more) = self
            .store
            .list(organization_id, page.page_size, after)
            .await?;
        let next_page_token = match items.last() {
            Some(last) if has_more => {
                let claims = CursorClaims::new(
                    actor,
                    scope,
                    COLLECTION,
                    "",
                    ORDER_ID,
                    last.id.to_string(),
                    None,
                )
                .map_err(ModelAccessAdminError::Pagination)?;
                Some(
                    codec
                        .encode(&claims)
                        .map_err(ModelAccessAdminError::Pagination)?,
                )
            }
            _ => None,
        };
        Ok(Page::new(items, next_page_token))
    }

    /// One scope's list; `NotFound` where none is set (the scope is
    /// unrestricted) or the scope is not the organization's.
    pub async fn get(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        scope: ModelAccessScope,
    ) -> Result<ModelAccessView, ModelAccessAdminError> {
        self.authorize(actor, organization_id, AdminPermission::BudgetRead)
            .await?;
        self.store
            .get(organization_id, list_id(organization_id, scope))
            .await?
            .ok_or(ModelAccessAdminError::NotFound)
    }

    /// Create or replace one scope's list.
    #[allow(clippy::too_many_arguments)]
    pub async fn set(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        scope: ModelAccessScope,
        input: ModelAccessInput,
        if_match: IfMatch,
        idempotency_key: AdminIdempotencyKey,
        request_id: Uuid,
    ) -> Result<MutationOutcome<ModelAccessWrite>, ModelAccessAdminError> {
        let aliases = input.validate().map_err(ModelAccessAdminError::Invalid)?;
        let target_id = list_id(organization_id, scope);
        let request = AdminMutationRequest {
            actor_id: actor,
            organization_id,
            scope: AdminScope::Organization(organization_id),
            permission: AdminPermission::BudgetWrite,
            route: route(scope).into(),
            method: "PUT".into(),
            operation: operation("model_access.set"),
            idempotency_key,
            target_id,
            parent_id: None,
            target: AuditTargetResource::ModelAccess,
            audit_action: audit_action("model_access.set"),
            if_match,
            request_id,
            body: serde_json::json!({
                "scope_kind": scope.kind(),
                "scope_id": scope.subject(),
                "aliases": aliases,
            }),
        };
        match self
            .admin
            .coordinator()
            .begin(request)
            .await
            .map_err(map_admin_error)?
        {
            // The recorded response, even if the list has since changed.
            MutationStart::Replay(record) => Ok(MutationOutcome {
                item: ModelAccessWrite {
                    list: replayed(
                        record
                            .response_metadata
                            .and_then(|metadata| metadata.snapshot),
                    )?,
                    created: false,
                },
                replayed: true,
            }),
            MutationStart::New(mut mutation) => {
                // Errors from here on drop the mutation, which releases the
                // idempotency claim.
                let tx = mutation.transaction();
                if !ModelAccessStore::scope_exists(tx, organization_id, scope).await? {
                    return Err(ModelAccessAdminError::NotFound);
                }
                let before = ModelAccessStore::view(tx, organization_id, target_id).await?;
                let created = ModelAccessStore::upsert(
                    tx,
                    organization_id,
                    target_id,
                    scope,
                    &aliases,
                    actor,
                )
                .await?;
                let stored = ModelAccessStore::view(tx, organization_id, target_id)
                    .await?
                    .ok_or(ModelAccessAdminError::NotFound)?;
                let next = mutation.next_version();
                // The version this commit writes, which is also the ETag.
                let list = ModelAccessView {
                    version: next.get(),
                    ..stored
                };
                let snapshot = serde_json::to_value(&list).map_err(|_| {
                    ModelAccessAdminError::Store("response snapshot is not serializable".into())
                })?;
                mutation
                    .commit(
                        before.map(|before| AuditSnapshot {
                            version: previous(next),
                            model_aliases: Some(before.aliases),
                            ..Default::default()
                        }),
                        Some(AuditSnapshot {
                            version: Some(next.get()),
                            model_aliases: Some(list.aliases.clone()),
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
                    item: ModelAccessWrite { list, created },
                    replayed: false,
                })
            }
        }
    }

    /// Remove one scope's list, so the scope adds no limit again.
    pub async fn delete(
        &self,
        actor: UserAccountId,
        organization_id: OrganizationId,
        scope: ModelAccessScope,
        if_match: IfMatch,
        idempotency_key: AdminIdempotencyKey,
        request_id: Uuid,
    ) -> Result<MutationOutcome<()>, ModelAccessAdminError> {
        let target_id = list_id(organization_id, scope);
        let request = AdminMutationRequest {
            actor_id: actor,
            organization_id,
            scope: AdminScope::Organization(organization_id),
            permission: AdminPermission::BudgetWrite,
            route: route(scope).into(),
            method: "DELETE".into(),
            operation: operation("model_access.delete"),
            idempotency_key,
            target_id,
            parent_id: None,
            target: AuditTargetResource::ModelAccess,
            audit_action: audit_action("model_access.deleted"),
            if_match,
            request_id,
            body: serde_json::json!({
                "scope_kind": scope.kind(),
                "scope_id": scope.subject(),
            }),
        };
        match self
            .admin
            .coordinator()
            .begin(request)
            .await
            .map_err(map_admin_error)?
        {
            MutationStart::Replay(_) => Ok(MutationOutcome {
                item: (),
                replayed: true,
            }),
            MutationStart::New(mut mutation) => {
                let tx = mutation.transaction();
                let Some(stored) = ModelAccessStore::view(tx, organization_id, target_id).await?
                else {
                    return Err(ModelAccessAdminError::NotFound);
                };
                if !ModelAccessStore::delete(tx, organization_id, target_id).await? {
                    return Err(ModelAccessAdminError::NotFound);
                }
                let next = mutation.next_version();
                mutation
                    .commit(
                        Some(AuditSnapshot {
                            version: previous(next),
                            model_aliases: Some(stored.aliases),
                            ..Default::default()
                        }),
                        None,
                        Some(IdempotencyResultMetadata {
                            resource_id: target_id,
                            version: Some(next.get()),
                            secret_unavailable_on_replay: false,
                            snapshot: None,
                        }),
                    )
                    .await
                    .map_err(map_admin_error)?;
                Ok(MutationOutcome {
                    item: (),
                    replayed: false,
                })
            }
        }
    }
}

/// Stable per (organization, scope), so set and delete address the same
/// versioned resource across re-creation.
pub(crate) fn list_id(organization_id: OrganizationId, scope: ModelAccessScope) -> Uuid {
    deterministic_target_id(&[
        "model_access",
        &organization_id.0.to_string(),
        scope.kind(),
        &scope.subject().to_string(),
    ])
}

fn route(scope: ModelAccessScope) -> &'static str {
    match scope {
        ModelAccessScope::Team(_) => ROUTE_TEAM_MODEL_ACCESS,
        ModelAccessScope::ServiceAccount(_) => ROUTE_SERVICE_ACCOUNT_MODEL_ACCESS,
        ModelAccessScope::ApiKey(_) => ROUTE_API_KEY_MODEL_ACCESS,
        ModelAccessScope::User(_) => ROUTE_USER_MODEL_ACCESS,
    }
}

fn replayed<T: serde::de::DeserializeOwned>(
    snapshot: Option<serde_json::Value>,
) -> Result<T, ModelAccessAdminError> {
    let snapshot = snapshot.ok_or(ModelAccessAdminError::NotFound)?;
    serde_json::from_value(snapshot)
        .map_err(|_| ModelAccessAdminError::Store("recorded response snapshot is invalid".into()))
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

fn map_admin_error(error: AdminStoreError) -> ModelAccessAdminError {
    match error {
        AdminStoreError::Authorization(_) => ModelAccessAdminError::Forbidden,
        AdminStoreError::ResourceNotFound => ModelAccessAdminError::NotFound,
        AdminStoreError::VersionConflict(conflict) => {
            ModelAccessAdminError::VersionConflict(conflict)
        }
        AdminStoreError::IdempotencyConflict => ModelAccessAdminError::IdempotencyConflict,
        AdminStoreError::IdempotencyInProgress => ModelAccessAdminError::IdempotencyInProgress,
        other => ModelAccessAdminError::Admin(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::identity::{ApiKeyId, ServiceAccountId, TeamId};

    #[test]
    fn list_ids_are_stable_per_tenant_and_scope() {
        let org = OrganizationId::new();
        let team = TeamId::new();
        assert_eq!(
            list_id(org, ModelAccessScope::Team(team)),
            list_id(org, ModelAccessScope::Team(team))
        );
        // The same uuid in two kinds of scope is two lists.
        let ids = [
            list_id(org, ModelAccessScope::Team(team)),
            list_id(
                org,
                ModelAccessScope::ServiceAccount(ServiceAccountId(team.0)),
            ),
            list_id(org, ModelAccessScope::ApiKey(ApiKeyId(team.0))),
            list_id(org, ModelAccessScope::User(UserAccountId(team.0))),
            list_id(OrganizationId::new(), ModelAccessScope::Team(team)),
        ];
        let distinct: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(distinct.len(), ids.len());
    }

    #[test]
    fn openapi_contract_documents_every_route() {
        let contract: serde_json::Value =
            serde_json::from_str(include_str!("../../openapi/admin-model-access-v1.json")).unwrap();
        let mut documented: Vec<&str> = contract["paths"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        documented.sort_unstable();
        let mut routes = vec![
            ROUTE_MODEL_ACCESS,
            ROUTE_TEAM_MODEL_ACCESS,
            ROUTE_SERVICE_ACCOUNT_MODEL_ACCESS,
            ROUTE_API_KEY_MODEL_ACCESS,
            ROUTE_USER_MODEL_ACCESS,
        ];
        routes.sort_unstable();
        assert_eq!(documented, routes);
    }
}
