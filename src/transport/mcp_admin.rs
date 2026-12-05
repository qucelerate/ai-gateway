// HTTP transport for the MCP gateway's administration (D-043), under
// `/api/admin/v1/organizations/{org}/catalog/mcp-servers`:
//
// - `GET` lists the active release's MCP servers, each with when its tools
//   were approved for its URL;
// - `GET .../{server}/tools` shows the server's latest discovery, the
//   approved snapshot in force and the drift between them;
// - `POST .../{server}/discover` calls the server's `initialize` and
//   `tools/list` and stores a new snapshot;
// - `POST .../{server}/approve` with `{"snapshot_id": ...}` approves one.
//
// Reads need `catalog_read`, writes `catalog_write`; writes need
// `Idempotency-Key` and are audited. Every response is `no-store`.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};

use crate::{
    application::mcp::{
        ApproveInput, DiscoveryError, McpAdminError, McpAdminService, ROUTE_MCP_APPROVE,
        ROUTE_MCP_DISCOVER, ROUTE_MCP_SERVERS, ROUTE_MCP_TOOLS,
    },
    domain::{
        auth::AuthCrypto,
        identity::{OrganizationId, UserAccountId},
    },
    persistence::auth::AuthStore,
    transport::admin_identities::{
        body_rejection, no_store, problem, request_context, require_idempotency_key,
    },
};

#[derive(Clone)]
pub struct McpAdminState {
    auth: AuthStore,
    crypto: Option<AuthCrypto>,
    service: Arc<McpAdminService>,
}

pub fn router(auth: AuthStore, crypto: Option<AuthCrypto>, service: McpAdminService) -> Router {
    Router::new()
        .route(ROUTE_MCP_SERVERS, get(list))
        .route(ROUTE_MCP_TOOLS, get(tools))
        .route(ROUTE_MCP_DISCOVER, post(discover))
        .route(ROUTE_MCP_APPROVE, post(approve))
        .with_state(McpAdminState {
            service: Arc::new(service),
            auth,
            crypto,
        })
        .layer(axum::middleware::map_response(no_store))
}

async fn list(
    State(state): State<McpAdminState>,
    headers: HeaderMap,
    Path(organization_id): Path<OrganizationId>,
) -> Response {
    let (id, _) = request_context(&headers);
    let path = ROUTE_MCP_SERVERS;
    let actor = match actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match state.service.servers(actor, organization_id).await {
        Ok(servers) => {
            (StatusCode::OK, Json(serde_json::json!({ "data": servers }))).into_response()
        }
        Err(error) => admin_problem(error, path, &id),
    }
}

async fn tools(
    State(state): State<McpAdminState>,
    headers: HeaderMap,
    Path((organization_id, server)): Path<(OrganizationId, String)>,
) -> Response {
    let (id, _) = request_context(&headers);
    let path = ROUTE_MCP_TOOLS;
    let actor = match actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match state.service.tools(actor, organization_id, &server).await {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(error) => admin_problem(error, path, &id),
    }
}

async fn discover(
    State(state): State<McpAdminState>,
    headers: HeaderMap,
    Path((organization_id, server)): Path<(OrganizationId, String)>,
) -> Response {
    let (id, request_id) = request_context(&headers);
    let path = ROUTE_MCP_DISCOVER;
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
        .discover(actor, organization_id, &server, idempotency_key, request_id)
        .await
    {
        Ok(outcome) => {
            let status = if outcome.replayed {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            };
            (status, Json(outcome.item)).into_response()
        }
        Err(error) => admin_problem(error, path, &id),
    }
}

async fn approve(
    State(state): State<McpAdminState>,
    headers: HeaderMap,
    Path((organization_id, server)): Path<(OrganizationId, String)>,
    body: Result<Json<ApproveInput>, JsonRejection>,
) -> Response {
    let (id, request_id) = request_context(&headers);
    let path = ROUTE_MCP_APPROVE;
    let actor = match actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let idempotency_key = match require_idempotency_key(&headers, path, &id) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let Json(input) = match body {
        Ok(body) => body,
        Err(rejection) => return body_rejection(rejection, path, &id),
    };
    match state
        .service
        .approve(
            actor,
            organization_id,
            &server,
            input,
            idempotency_key,
            request_id,
        )
        .await
    {
        Ok(outcome) => (StatusCode::OK, Json(outcome.item)).into_response(),
        Err(error) => admin_problem(error, path, &id),
    }
}

async fn actor(
    state: &McpAdminState,
    headers: &HeaderMap,
    path: &str,
    id: &str,
) -> Result<UserAccountId, Response> {
    match crate::transport::admin_auth::admin_actor(&state.auth, state.crypto.as_ref(), headers)
        .await
    {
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

fn admin_problem(error: McpAdminError, path: &str, id: &str) -> Response {
    match error {
        McpAdminError::Forbidden => problem(
            StatusCode::FORBIDDEN,
            "forbidden",
            "administrative permission denied",
            path,
            id,
        ),
        McpAdminError::NotFound => problem(
            StatusCode::NOT_FOUND,
            "not_found",
            "resource does not exist in the requested scope",
            path,
            id,
        ),
        McpAdminError::Discovery(DiscoveryError::Upstream(error)) => problem(
            StatusCode::BAD_GATEWAY,
            "mcp_server_unreachable",
            error.detail(),
            path,
            id,
        ),
        McpAdminError::Discovery(DiscoveryError::Failed(detail)) => problem(
            StatusCode::BAD_GATEWAY,
            "mcp_discovery_failed",
            format!("discovery failed and nothing was stored: {detail}"),
            path,
            id,
        ),
        McpAdminError::VersionConflict(conflict) => problem(
            StatusCode::CONFLICT,
            "version_conflict",
            format!(
                "resource version conflict; current version is {}",
                conflict.current.get()
            ),
            path,
            id,
        ),
        McpAdminError::IdempotencyConflict => problem(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            "Idempotency-Key conflicts with a different request",
            path,
            id,
        ),
        McpAdminError::IdempotencyInProgress => problem(
            StatusCode::CONFLICT,
            "idempotency_in_progress",
            "idempotent request is already in progress",
            path,
            id,
        ),
        McpAdminError::Store(_) | McpAdminError::Admin(_) => {
            tracing::warn!(error = ?error, "MCP administration failure");
            problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
                "catalog store unavailable",
                path,
                id,
            )
        }
    }
}
