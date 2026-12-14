// HTTP transport for model access lists (D-056) under
// `/api/admin/v1/organizations/{org}/model-access`: list the organization's
// lists, and read, set or delete the list of a team, a service account, an
// API key or a user.
//
// Every route requires a session or an agent token and responds with
// `Cache-Control: no-store`. Writes require `Idempotency-Key` and `If-Match`
// (`*` for any state). Problems share the admin lanes'
// `application/problem+json` shape.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection, rejection::QueryRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use uuid::Uuid;

use crate::{
    application::model_access::{
        ModelAccessAdminError, ModelAccessAdminService, ROUTE_API_KEY_MODEL_ACCESS,
        ROUTE_MODEL_ACCESS, ROUTE_SERVICE_ACCOUNT_MODEL_ACCESS, ROUTE_TEAM_MODEL_ACCESS,
        ROUTE_USER_MODEL_ACCESS,
    },
    domain::{
        auth::AuthCrypto,
        identity::{ApiKeyId, OrganizationId, ServiceAccountId, TeamId, UserAccountId},
        model_access::{ModelAccessInput, ModelAccessScope},
        pagination::{PageRequest, PaginationError, SignedCursorCodec},
    },
    persistence::{admin::AdminStore, auth::AuthStore, model_access::ModelAccessStore},
    transport::admin_identities::{
        body_rejection, no_store, pagination_problem, problem, request_context,
        require_idempotency_key, require_if_match, set_etag,
    },
};

#[derive(Clone)]
pub struct ModelAccessState {
    auth: AuthStore,
    crypto: Option<AuthCrypto>,
    service: Arc<ModelAccessAdminService>,
}

/// The scope kind a path's segment names, and its route.
#[derive(Clone, Copy)]
enum Kind {
    Team,
    ServiceAccount,
    ApiKey,
    User,
}

impl Kind {
    fn scope(self, id: Uuid) -> ModelAccessScope {
        match self {
            Self::Team => ModelAccessScope::Team(TeamId(id)),
            Self::ServiceAccount => ModelAccessScope::ServiceAccount(ServiceAccountId(id)),
            Self::ApiKey => ModelAccessScope::ApiKey(ApiKeyId(id)),
            Self::User => ModelAccessScope::User(UserAccountId(id)),
        }
    }

    fn route(self) -> &'static str {
        match self {
            Self::Team => ROUTE_TEAM_MODEL_ACCESS,
            Self::ServiceAccount => ROUTE_SERVICE_ACCOUNT_MODEL_ACCESS,
            Self::ApiKey => ROUTE_API_KEY_MODEL_ACCESS,
            Self::User => ROUTE_USER_MODEL_ACCESS,
        }
    }
}

pub fn router(
    auth: AuthStore,
    admin: AdminStore,
    crypto: Option<AuthCrypto>,
    store: ModelAccessStore,
) -> Router {
    let service = Arc::new(ModelAccessAdminService::new(
        admin,
        store,
        crypto.clone().map(SignedCursorCodec::new),
    ));
    let mut router = Router::new().route(ROUTE_MODEL_ACCESS, get(list));
    for kind in [Kind::Team, Kind::ServiceAccount, Kind::ApiKey, Kind::User] {
        router = router.route(
            kind.route(),
            get(
                move |state: State<ModelAccessState>,
                      headers: HeaderMap,
                      Path((org, id)): Path<(OrganizationId, Uuid)>| {
                    read(state, headers, org, kind, id)
                },
            )
            .put(
                move |state: State<ModelAccessState>,
                      headers: HeaderMap,
                      Path((org, id)): Path<(OrganizationId, Uuid)>,
                      body: Result<Json<ModelAccessInput>, JsonRejection>| {
                    set(state, headers, org, kind, id, body)
                },
            )
            .delete(
                move |state: State<ModelAccessState>,
                      headers: HeaderMap,
                      Path((org, id)): Path<(OrganizationId, Uuid)>| {
                    delete(state, headers, org, kind, id)
                },
            ),
        );
    }
    router
        .with_state(ModelAccessState {
            auth,
            crypto,
            service,
        })
        .layer(axum::middleware::map_response(no_store))
}

async fn list(
    State(state): State<ModelAccessState>,
    headers: HeaderMap,
    Path(organization_id): Path<OrganizationId>,
    page: Result<Query<PageRequest>, QueryRejection>,
) -> Response {
    let (id, _) = request_context(&headers);
    let path = ROUTE_MODEL_ACCESS;
    let actor = match human_actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let Ok(Query(page)) = page else {
        return pagination_problem(PaginationError::LimitOutOfBounds, path, &id);
    };
    if let Err(error) = page.validate() {
        return pagination_problem(error, path, &id);
    }
    match state.service.list(actor, organization_id, &page).await {
        Ok(page) => (StatusCode::OK, Json(page)).into_response(),
        Err(error) => model_access_problem(error, path, &id),
    }
}

async fn read(
    State(state): State<ModelAccessState>,
    headers: HeaderMap,
    organization_id: OrganizationId,
    kind: Kind,
    subject: Uuid,
) -> Response {
    let (id, _) = request_context(&headers);
    let path = kind.route();
    let actor = match human_actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match state
        .service
        .get(actor, organization_id, kind.scope(subject))
        .await
    {
        Ok(list) => {
            let version = list.version;
            let mut response = (StatusCode::OK, Json(list)).into_response();
            set_etag(&mut response, version);
            response
        }
        Err(error) => model_access_problem(error, path, &id),
    }
}

async fn set(
    State(state): State<ModelAccessState>,
    headers: HeaderMap,
    organization_id: OrganizationId,
    kind: Kind,
    subject: Uuid,
    body: Result<Json<ModelAccessInput>, JsonRejection>,
) -> Response {
    let (id, request_id) = request_context(&headers);
    let path = kind.route();
    let actor = match human_actor(&state, &headers, path, &id).await {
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
        .set(
            actor,
            organization_id,
            kind.scope(subject),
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
            let version = outcome.item.list.version;
            let mut response = (status, Json(outcome.item.list)).into_response();
            set_etag(&mut response, version);
            response
        }
        Err(error) => model_access_problem(error, path, &id),
    }
}

async fn delete(
    State(state): State<ModelAccessState>,
    headers: HeaderMap,
    organization_id: OrganizationId,
    kind: Kind,
    subject: Uuid,
) -> Response {
    let (id, request_id) = request_context(&headers);
    let path = kind.route();
    let actor = match human_actor(&state, &headers, path, &id).await {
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
    match state
        .service
        .delete(
            actor,
            organization_id,
            kind.scope(subject),
            if_match,
            idempotency_key,
            request_id,
        )
        .await
    {
        Ok(outcome) if outcome.replayed => {
            (StatusCode::OK, Json(serde_json::json!({ "deleted": true }))).into_response()
        }
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => model_access_problem(error, path, &id),
    }
}

async fn human_actor(
    state: &ModelAccessState,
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

fn model_access_problem(error: ModelAccessAdminError, path: &str, id: &str) -> Response {
    match error {
        ModelAccessAdminError::AuthenticationUnavailable => problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "authentication_unavailable",
            "authentication service unavailable",
            path,
            id,
        ),
        ModelAccessAdminError::Forbidden => problem(
            StatusCode::FORBIDDEN,
            "forbidden",
            "administrative permission denied",
            path,
            id,
        ),
        ModelAccessAdminError::NotFound => problem(
            StatusCode::NOT_FOUND,
            "not_found",
            "resource does not exist in the requested scope",
            path,
            id,
        ),
        ModelAccessAdminError::Invalid(error) => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_model_access",
            error.to_string(),
            path,
            id,
        ),
        ModelAccessAdminError::Pagination(error) => pagination_problem(error, path, id),
        ModelAccessAdminError::VersionConflict(conflict) => problem(
            StatusCode::CONFLICT,
            "version_conflict",
            format!(
                "resource version conflict; current version is {}",
                conflict.current.get()
            ),
            path,
            id,
        ),
        ModelAccessAdminError::IdempotencyConflict => problem(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            "Idempotency-Key conflicts with a different request",
            path,
            id,
        ),
        ModelAccessAdminError::IdempotencyInProgress => problem(
            StatusCode::CONFLICT,
            "idempotency_in_progress",
            "idempotent request is already in progress",
            path,
            id,
        ),
        ModelAccessAdminError::Store(_) | ModelAccessAdminError::Admin(_) => {
            tracing::warn!(error = ?error, "model access lane failure");
            problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
                "model access store unavailable",
                path,
                id,
            )
        }
    }
}
