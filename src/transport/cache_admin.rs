// HTTP transport for response cache administration (D-045):
// `GET`/`PUT .../cache-policy`, `GET .../cache-entries`,
// `DELETE .../cache-entries/{entry}` and `POST .../cache-invalidations`.
//
// Every route requires a session or an agent token and responds with
// `Cache-Control: no-store`. Writes require `Idempotency-Key`; setting the
// policy also requires `If-Match` (`*` for any state). Problems share the
// admin lanes' `application/problem+json` shape.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use uuid::Uuid;

use crate::{
    application::cache_admin::{
        CacheAdminError, CacheAdminService, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, ROUTE_CACHE_ENTRIES,
        ROUTE_CACHE_ENTRY, ROUTE_CACHE_INVALIDATIONS, ROUTE_CACHE_POLICY,
    },
    domain::{
        auth::AuthCrypto,
        identity::{OrganizationId, UserAccountId},
        semantic_cache::CachePolicyInput,
    },
    persistence::{admin::AdminStore, auth::AuthStore, semantic_cache::SemanticCacheStore},
    transport::admin_identities::{
        body_rejection, no_store, problem, request_context, require_idempotency_key,
        require_if_match, set_etag,
    },
};

#[derive(Clone)]
pub struct CacheAdminState {
    auth: AuthStore,
    crypto: Option<AuthCrypto>,
    service: Arc<CacheAdminService>,
}

pub fn router(
    auth: AuthStore,
    admin: AdminStore,
    crypto: Option<AuthCrypto>,
    store: SemanticCacheStore,
) -> Router {
    Router::new()
        .route(ROUTE_CACHE_POLICY, get(get_policy).put(set_policy))
        .route(ROUTE_CACHE_ENTRIES, get(entries))
        .route(ROUTE_CACHE_ENTRY, delete(mark_wrong))
        .route(ROUTE_CACHE_INVALIDATIONS, post(invalidate))
        .with_state(CacheAdminState {
            service: Arc::new(CacheAdminService::new(admin, store)),
            auth,
            crypto,
        })
        .layer(axum::middleware::map_response(no_store))
}

async fn get_policy(
    State(state): State<CacheAdminState>,
    headers: HeaderMap,
    Path(organization_id): Path<OrganizationId>,
) -> Response {
    let (id, _) = request_context(&headers);
    let path = ROUTE_CACHE_POLICY;
    let actor = match actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match state.service.policy(actor, organization_id).await {
        Ok(policy) => {
            let version = policy.version;
            let mut response = (StatusCode::OK, Json(policy)).into_response();
            if version > 0 {
                set_etag(&mut response, version);
            }
            response
        }
        Err(error) => cache_problem(error, path, &id),
    }
}

async fn set_policy(
    State(state): State<CacheAdminState>,
    headers: HeaderMap,
    Path(organization_id): Path<OrganizationId>,
    body: Result<Json<CachePolicyInput>, JsonRejection>,
) -> Response {
    let (id, request_id) = request_context(&headers);
    let path = ROUTE_CACHE_POLICY;
    let actor = match actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let idempotency_key = match require_idempotency_key(&headers, path, &id) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let if_match = match require_if_match(&headers, path, &id) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Json(input) = match body {
        Ok(body) => body,
        Err(rejection) => return body_rejection(rejection, path, &id),
    };
    match state
        .service
        .set_policy(
            actor,
            organization_id,
            input,
            if_match,
            idempotency_key,
            request_id,
        )
        .await
    {
        Ok(outcome) => {
            let status = if outcome.item.created && !outcome.replayed {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            let version = outcome.item.policy.version;
            let mut response = (status, Json(outcome.item.policy)).into_response();
            set_etag(&mut response, version);
            response
        }
        Err(error) => cache_problem(error, path, &id),
    }
}

/// The entries list's query string.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EntriesParams {
    alias: Option<String>,
    #[serde(default)]
    include_deleted: bool,
    page_size: Option<u32>,
    before: Option<Uuid>,
}

async fn entries(
    State(state): State<CacheAdminState>,
    headers: HeaderMap,
    Path(organization_id): Path<OrganizationId>,
    params: Result<Query<EntriesParams>, QueryRejection>,
) -> Response {
    let (id, _) = request_context(&headers);
    let path = ROUTE_CACHE_ENTRIES;
    let actor = match actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let invalid =
        |detail: String| problem(StatusCode::BAD_REQUEST, "invalid_query", detail, path, &id);
    let Query(params) = match params {
        Ok(params) => params,
        Err(rejection) => return invalid(rejection.body_text()),
    };
    let page_size = params.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
        return invalid(format!("page_size must be between 1 and {MAX_PAGE_SIZE}"));
    }
    match state
        .service
        .entries(
            actor,
            organization_id,
            params.alias,
            params.include_deleted,
            page_size,
            params.before,
        )
        .await
    {
        Ok(page) => (StatusCode::OK, Json(page)).into_response(),
        Err(error) => cache_problem(error, path, &id),
    }
}

async fn mark_wrong(
    State(state): State<CacheAdminState>,
    headers: HeaderMap,
    Path((organization_id, entry_id)): Path<(OrganizationId, Uuid)>,
) -> Response {
    let (id, request_id) = request_context(&headers);
    let path = ROUTE_CACHE_ENTRY;
    let actor = match actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let idempotency_key = match require_idempotency_key(&headers, path, &id) {
        Ok(key) => key,
        Err(response) => return response,
    };
    match state
        .service
        .mark_wrong(
            actor,
            organization_id,
            entry_id,
            idempotency_key,
            request_id,
        )
        .await
    {
        Ok(outcome) => (StatusCode::OK, Json(outcome.item)).into_response(),
        Err(error) => cache_problem(error, path, &id),
    }
}

/// `POST .../cache-invalidations`: `{}` ends every live entry,
/// `{"alias": "..."}` one alias's.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InvalidationBody {
    alias: Option<String>,
}

async fn invalidate(
    State(state): State<CacheAdminState>,
    headers: HeaderMap,
    Path(organization_id): Path<OrganizationId>,
    body: Result<Json<InvalidationBody>, JsonRejection>,
) -> Response {
    let (id, request_id) = request_context(&headers);
    let path = ROUTE_CACHE_INVALIDATIONS;
    let actor = match actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let idempotency_key = match require_idempotency_key(&headers, path, &id) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let Json(body) = match body {
        Ok(body) => body,
        Err(rejection) => return body_rejection(rejection, path, &id),
    };
    match state
        .service
        .invalidate(
            actor,
            organization_id,
            body.alias,
            idempotency_key,
            request_id,
        )
        .await
    {
        Ok(outcome) => (StatusCode::OK, Json(outcome.item)).into_response(),
        Err(error) => cache_problem(error, path, &id),
    }
}

async fn actor(
    state: &CacheAdminState,
    headers: &HeaderMap,
    path: &str,
    id: &str,
) -> Result<UserAccountId, Response> {
    let session =
        crate::transport::admin_auth::admin_actor(&state.auth, state.crypto.as_ref(), headers)
            .await;
    match session {
        Ok(Some(actor)) => Ok(actor),
        Ok(None) => Err(problem(
            StatusCode::UNAUTHORIZED,
            "authentication_required",
            "a session or an agent token is required",
            path,
            id,
        )),
        Err(_) => Err(problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "authentication_unavailable",
            "authentication service unavailable",
            path,
            id,
        )),
    }
}

fn cache_problem(error: CacheAdminError, path: &str, id: &str) -> Response {
    match error {
        CacheAdminError::Forbidden => problem(
            StatusCode::FORBIDDEN,
            "forbidden",
            "administrative permission denied",
            path,
            id,
        ),
        CacheAdminError::NotFound => problem(
            StatusCode::NOT_FOUND,
            "not_found",
            "resource does not exist in the requested scope",
            path,
            id,
        ),
        CacheAdminError::Invalid(error) => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_cache_policy",
            error.to_string(),
            path,
            id,
        ),
        CacheAdminError::VersionConflict(conflict) => problem(
            StatusCode::CONFLICT,
            "version_conflict",
            format!(
                "resource version conflict; current version is {}",
                conflict.current.get()
            ),
            path,
            id,
        ),
        CacheAdminError::IdempotencyConflict => problem(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            "Idempotency-Key conflicts with a different request",
            path,
            id,
        ),
        CacheAdminError::IdempotencyInProgress => problem(
            StatusCode::CONFLICT,
            "idempotency_in_progress",
            "idempotent request is already in progress",
            path,
            id,
        ),
        CacheAdminError::Store(_) | CacheAdminError::Admin(_) => {
            tracing::warn!(error = ?error, "cache admin lane failure");
            problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
                "cache store unavailable",
                path,
                id,
            )
        }
    }
}
