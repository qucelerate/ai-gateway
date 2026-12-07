// HTTP transport for the MCP gateway's administration (D-043), under
// `/api/admin/v1/organizations/{org}/catalog/mcp-servers`:
//
// - `GET` lists the active release's MCP servers, each with when its tools
//   were approved for its URL;
// - `GET .../{server}/tools` shows the server's latest discovery, the
//   approved snapshot in force and the drift between them;
// - `POST .../{server}/discover` calls the server's `initialize` and
//   `tools/list` and stores a new snapshot;
// - `POST .../{server}/approve` with `{"snapshot_id": ...}` approves one;
// - `GET`, `PUT` and `DELETE .../{server}/policy` read, replace and remove
//   the server's access policy, limits and prices (D-044);
// - `GET .../catalog/mcp-calls` lists recorded tool calls, newest first,
//   filtered by server, tool, outcome, service account and time.
//
// Reads need `catalog_read`, writes `catalog_write`; writes need
// `Idempotency-Key` and are audited. Every response is `no-store`.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};

use crate::{
    application::mcp::{
        ApproveInput, DiscoveryError, McpAdminError, McpAdminService, ROUTE_MCP_APPROVE,
        ROUTE_MCP_CALLS, ROUTE_MCP_DISCOVER, ROUTE_MCP_POLICY, ROUTE_MCP_SERVERS, ROUTE_MCP_TOOLS,
    },
    domain::{
        admin::AdminScope,
        auth::AuthCrypto,
        identity::{OrganizationId, UserAccountId},
        mcp_policy::McpPolicyInput,
        pagination::{CursorClaims, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, SignedCursorCodec},
    },
    persistence::{auth::AuthStore, mcp_policy::CallQuery},
    transport::admin_identities::{
        body_rejection, no_store, problem, request_context, require_idempotency_key,
        require_if_match, set_etag,
    },
};

/// The calls list's page tokens name this collection and order.
const CALLS_COLLECTION: &str = "mcp_calls";
const CALLS_ORDER: &str = "started_at_desc";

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
        .route(
            ROUTE_MCP_POLICY,
            get(get_policy).put(set_policy).delete(delete_policy),
        )
        .route(ROUTE_MCP_CALLS, get(calls))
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

async fn get_policy(
    State(state): State<McpAdminState>,
    headers: HeaderMap,
    Path((organization_id, server)): Path<(OrganizationId, String)>,
) -> Response {
    let (id, _) = request_context(&headers);
    let path = ROUTE_MCP_POLICY;
    let actor = match actor(&state, &headers, path, &id).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match state.service.policy(actor, organization_id, &server).await {
        Ok(policy) => {
            let version = policy.version;
            let mut response = (StatusCode::OK, Json(policy)).into_response();
            if version > 0 {
                set_etag(&mut response, version);
            }
            response
        }
        Err(error) => admin_problem(error, path, &id),
    }
}

async fn set_policy(
    State(state): State<McpAdminState>,
    headers: HeaderMap,
    Path((organization_id, server)): Path<(OrganizationId, String)>,
    body: Result<Json<McpPolicyInput>, JsonRejection>,
) -> Response {
    let (id, request_id) = request_context(&headers);
    let path = ROUTE_MCP_POLICY;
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
            &server,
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
        Err(error) => admin_problem(error, path, &id),
    }
}

async fn delete_policy(
    State(state): State<McpAdminState>,
    headers: HeaderMap,
    Path((organization_id, server)): Path<(OrganizationId, String)>,
) -> Response {
    let (id, request_id) = request_context(&headers);
    let path = ROUTE_MCP_POLICY;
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
    match state
        .service
        .delete_policy(
            actor,
            organization_id,
            &server,
            if_match,
            idempotency_key,
            request_id,
        )
        .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => admin_problem(error, path, &id),
    }
}

/// The calls list's query string.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CallsParams {
    server: Option<String>,
    tool: Option<String>,
    outcome: Option<String>,
    service_account_id: Option<uuid::Uuid>,
    from: Option<chrono::DateTime<chrono::Utc>>,
    to: Option<chrono::DateTime<chrono::Utc>>,
    page_size: Option<u32>,
    page_token: Option<String>,
}

async fn calls(
    State(state): State<McpAdminState>,
    headers: HeaderMap,
    Path(organization_id): Path<OrganizationId>,
    params: Result<Query<CallsParams>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let (id, _) = request_context(&headers);
    let path = ROUTE_MCP_CALLS;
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
    let query = CallQuery {
        server: params.server,
        tool: params.tool,
        outcome: params.outcome,
        service_account_id: params.service_account_id,
        from: params.from,
        to: params.to,
    };
    let Some(codec) = state.crypto.clone().map(SignedCursorCodec::new) else {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "authentication_unavailable",
            "authentication service unavailable",
            path,
            &id,
        );
    };
    let scope = AdminScope::Organization(organization_id);
    let filters = {
        use sha2::Digest as _;
        sha2::Sha256::digest(query.normalized().as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let before = match params.page_token.as_deref() {
        None => None,
        Some(token) => {
            let keyset = codec
                .decode_and_validate(token, actor, scope, CALLS_COLLECTION, &filters, CALLS_ORDER)
                .ok()
                .and_then(|claims| parse_keyset(&claims.last_keyset));
            match keyset {
                Some(keyset) => Some(keyset),
                None => {
                    return problem(
                        StatusCode::BAD_REQUEST,
                        "invalid_page_token",
                        "page_token is not one this list issued for these filters",
                        path,
                        &id,
                    );
                }
            }
        }
    };
    match state
        .service
        .calls(actor, organization_id, &query, page_size, before)
        .await
    {
        Ok((items, more)) => {
            let next_page_token = match items.last() {
                Some(last) if more => CursorClaims::new(
                    actor,
                    scope,
                    CALLS_COLLECTION,
                    &filters,
                    CALLS_ORDER,
                    format!("{}|{}", last.started_at.to_rfc3339(), last.id),
                    None,
                )
                .and_then(|claims| codec.encode(&claims))
                .ok(),
                _ => None,
            };
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "data": items,
                    "next_page_token": next_page_token,
                })),
            )
                .into_response()
        }
        Err(error) => admin_problem(error, path, &id),
    }
}

fn parse_keyset(claim: &str) -> Option<(chrono::DateTime<chrono::Utc>, uuid::Uuid)> {
    let (at, id) = claim.split_once('|')?;
    let at = chrono::DateTime::parse_from_rfc3339(at)
        .ok()?
        .with_timezone(&chrono::Utc);
    Some((at, uuid::Uuid::parse_str(id).ok()?))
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
        McpAdminError::InvalidPolicy(error) => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_mcp_policy",
            error.to_string(),
            path,
            id,
        ),
        McpAdminError::InvalidQuery(detail) => {
            problem(StatusCode::BAD_REQUEST, "invalid_query", detail, path, id)
        }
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
