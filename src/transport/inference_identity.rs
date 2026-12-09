//! Zero-inference observation of the actual bearer credential, never admission.
use super::inference::{ProblemCode, problem_with_detail};
use crate::{
    application::AppState,
    domain::identity::{ApiKeyId, ApiKeyScope, OrganizationId, ServiceAccountId},
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use uuid::Uuid;

pub const PATH: &str = "/api/inference/v1/identity";
#[derive(Serialize)]
struct IdentityResponse<'a> {
    organization_id: OrganizationId,
    service_account_id: ServiceAccountId,
    api_key_id: ApiKeyId,
    scopes: Vec<&'static str>,
    deployment_issuer: &'a str,
}
fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
fn failure(
    status: StatusCode,
    code: ProblemCode,
    detail: &'static str,
    request_id: &str,
) -> Response {
    no_store(problem_with_detail(status, code, detail, PATH, request_id))
}
/// Authenticates only an inference gw_ bearer. It does not read end-user,
/// provider, model, budget, reservation, browser or admin-session state.
/// The existing authenticator may update throttled last-used telemetry.
pub async fn identity(State(state): State<AppState>, uri: Uri, headers: HeaderMap) -> Response {
    let request_id = Uuid::new_v4().to_string();
    let verified = match super::inference::authenticate(
        &state,
        &headers,
        &[ApiKeyScope::Inference],
        &request_id,
        PATH,
    )
    .await
    {
        Ok(identity) => identity,
        Err(response) => return no_store(response),
    };
    if uri.query().is_some() {
        return failure(
            StatusCode::BAD_REQUEST,
            ProblemCode::IdentityRequestInvalid,
            "identity requests take no query parameters",
            &request_id,
        );
    }
    let Some(issuer) = state.inference_identity_issuer() else {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            ProblemCode::IdentityUnavailable,
            "identity metadata unavailable",
            &request_id,
        );
    };
    let Some(api_key_id) = verified.api_key_id else {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            ProblemCode::IdentityUnavailable,
            "identity metadata unavailable",
            &request_id,
        );
    };
    let mut scopes: Vec<_> = verified.scopes.iter().map(|scope| scope.as_str()).collect();
    scopes.sort_unstable();
    scopes.dedup();
    no_store(
        Json(IdentityResponse {
            organization_id: verified.organization_id,
            service_account_id: verified.service_account_id,
            api_key_id,
            scopes,
            deployment_issuer: issuer,
        })
        .into_response(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn response_is_only_verified_identifiers_and_deployment_metadata() {
        let value = serde_json::to_value(IdentityResponse {
            organization_id: OrganizationId::new(),
            service_account_id: ServiceAccountId::new(),
            api_key_id: ApiKeyId::new(),
            scopes: vec!["inference"],
            deployment_issuer: "gateway-dev",
        })
        .unwrap();
        assert_eq!(
            value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "api_key_id",
                "deployment_issuer",
                "organization_id",
                "scopes",
                "service_account_id"
            ]
        );
    }
    #[test]
    fn issuer_is_explicit_bounded_and_not_defaulted_from_hostname() {
        use crate::config::{AppConfig, GatewayCommand, InferenceIdentityIssuer};
        for bad in [
            "",
            "Gateway",
            "gateway.prod",
            "gateway/prod",
            " gateway",
            "gateway\n",
        ] {
            assert!(InferenceIdentityIssuer::parse(bad).is_err());
        }
        assert!(InferenceIdentityIssuer::parse(&"a".repeat(65)).is_err());
        assert_eq!(
            InferenceIdentityIssuer::parse("gateway-prod")
                .unwrap()
                .as_str(),
            "gateway-prod"
        );
        let config = AppConfig::from_lookup(GatewayCommand::Run, &|name| match name {
            "DATABASE_URL" => Some("postgres://unused@127.0.0.1/unused".into()),
            "GATEWAY_PROFILE" => Some("data-plane".into()),
            "API_KEY_PEPPER" => Some("identity-test-pepper-00000000000000".into()),
            "GATEWAY_INSTANCE_ID" => Some("hostname-must-not-be-issuer".into()),
            _ => None,
        })
        .unwrap();
        assert!(config.inference_identity_issuer.is_none());
        let configured = AppConfig::from_lookup(GatewayCommand::Run, &|name| match name {
            "DATABASE_URL" => Some("postgres://unused@127.0.0.1/unused".into()),
            "GATEWAY_PROFILE" => Some("data-plane".into()),
            "API_KEY_PEPPER" => Some("identity-test-pepper-00000000000000".into()),
            "GATEWAY_IDENTITY_ISSUER" => Some("gateway-test".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            configured.inference_identity_issuer.unwrap().as_str(),
            "gateway-test"
        );
    }
}
