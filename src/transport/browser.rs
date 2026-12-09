//! Browser apps (D-042): a web page calls one model alias directly with a
//! browser client secret its app's server mints, and the Gemini API's
//! prefix answers browsers' CORS requests.
//!
//! A page must never hold a gateway key, so a request that carries an
//! `Origin` header (as every browser sends on a cross-origin call) is taken
//! only with a browser client secret minted for that exact origin and the
//! alias the request names. Preflights are answered for any origin: what a
//! page may do is decided when its request arrives, before anything is held
//! or sent, never by the preflight.
//!
//! A secret minted without an origin is a server's: for a client that can
//! send its key only in the URL (Gemini Live's SDK, `transport::gemini_live`),
//! where a gateway key is never taken. It is taken only from a request that
//! carries no `Origin`, so no page can use it.

use axum::{
    Json,
    extract::{Json as JsonExtractor, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{
            ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
            ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, ACCESS_CONTROL_MAX_AGE,
            ACCESS_CONTROL_REQUEST_HEADERS, ORIGIN, VARY,
        },
    },
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    application::AppState,
    domain::{
        identity::{ApiKeyScope, VerifiedIdentity},
        public_request::MAX_MODEL_ALIAS_CHARS,
    },
    persistence::browser_secrets::{BrowserSecret, SECRET_PREFIX},
    transport::inference::{
        ProblemCode, REQUEST_ID_HEADER, authenticate, body_rejection, end_user, problem,
        problem_with_detail, request_id, unauthorized,
    },
};

pub(crate) const CLIENT_SECRETS_PATH: &str = "/api/inference/v1/client_secrets";

/// The shortest and longest a browser client secret lives, and its default,
/// in seconds.
const MIN_SECONDS: u32 = 60;
const MAX_SECONDS: u32 = 3_600;
const DEFAULT_SECONDS: u32 = 600;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientSecretBody {
    model: String,
    /// The page's origin; `None` for a secret a server without one (Gemini
    /// Live from Node, say) sends in a URL.
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    expires_in: Option<u32>,
    #[serde(default)]
    user: Option<String>,
}

fn invalid(detail: &'static str, path: &str, id: &str) -> Response {
    problem_with_detail(
        StatusCode::BAD_REQUEST,
        ProblemCode::InvalidRequestBody,
        detail,
        path,
        id,
    )
}

pub(crate) fn refused(detail: &'static str, path: &str, id: &str) -> Response {
    problem_with_detail(
        StatusCode::FORBIDDEN,
        ProblemCode::BrowserCredentialRefused,
        detail,
        path,
        id,
    )
}

/// `origin` as a browser's `Origin` header writes it (`https://app.example`
/// or `http://localhost:5173`: scheme, host and any port that is not the
/// scheme's default, no path), or `None` when it is anything else.
pub(crate) fn web_origin(origin: &str) -> Option<String> {
    let url = url::Url::parse(origin).ok()?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let canonical = url.origin().ascii_serialization();
    (canonical == origin).then_some(canonical)
}

/// `POST /api/inference/v1/client_secrets`: a secret a page sends in place
/// of a key to call `model` (through the Gemini API's endpoints) from
/// `origin` only, or, minted without one, only in a request that carries no
/// `Origin` (a server's, such as Gemini Live from Node, whose key goes in
/// the URL), bound to the minting key (its budgets, limits and
/// revocation), its service account and the end user, and taken on every
/// call until it expires `expires_in` seconds (60 to 3,600, 600 by default)
/// later.
pub async fn client_secrets(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<JsonExtractor<ClientSecretBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let id = request_id(&headers);
    let path = CLIENT_SECRETS_PATH;
    // A page may not mint its own: the key minting is the server's.
    if headers.contains_key(ORIGIN) {
        return refused(
            "a browser client secret is minted by the app's server with its key, never from a page",
            path,
            &id,
        );
    }
    let identity = match authenticate(&state, &headers, &[ApiKeyScope::Inference], &id, path).await
    {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    let body = match body {
        Ok(JsonExtractor(body)) => body,
        Err(rejection) => return body_rejection(rejection, path, &id),
    };
    if body.model.trim().is_empty() || body.model.chars().count() > MAX_MODEL_ALIAS_CHARS {
        return invalid(
            "model must name a model alias of 1 to 128 characters",
            path,
            &id,
        );
    }
    let origin = match body.origin.as_deref().map(web_origin) {
        None => None,
        Some(Some(origin)) => Some(origin),
        Some(None) => {
            return invalid(
                "origin must be a web page's origin as its browser sends it: https://host or http://host:port, with no path",
                path,
                &id,
            );
        }
    };
    let seconds = body.expires_in.unwrap_or(DEFAULT_SECONDS);
    if !(MIN_SECONDS..=MAX_SECONDS).contains(&seconds) {
        return invalid("expires_in must be 60 to 3600 seconds", path, &id);
    }
    let identity = match end_user(&headers, body.user.as_deref(), path, &id) {
        Ok(end_user) => VerifiedIdentity {
            end_user,
            ..identity
        },
        Err(response) => return response,
    };
    // Only an alias the key may call now, for something the Gemini API's
    // endpoints serve: chat, images, embeddings or Live (realtime).
    let listed = state
        .inference()
        .models(&identity)
        .await
        .into_iter()
        .any(|model| {
            model.name == body.model
                && model.operations.iter().any(|operation| {
                    matches!(
                        *operation,
                        "chat" | "image_generation" | "embeddings" | "realtime"
                    )
                })
        });
    if !listed {
        return problem(
            StatusCode::NOT_FOUND,
            ProblemCode::ModelUnavailable,
            path,
            &id,
        );
    }
    match state
        .browser_secrets()
        .mint(&identity, &body.model, origin.as_deref(), seconds)
        .await
    {
        Ok(secret) => {
            let mut response = (
                StatusCode::OK,
                Json(json!({
                    "value": secret.value,
                    "expires_at": secret.expires_at.timestamp(),
                    "model": body.model,
                    "origin": origin,
                })),
            )
                .into_response();
            response.headers_mut().insert(
                REQUEST_ID_HEADER,
                HeaderValue::from_str(&id).unwrap_or_else(|_| HeaderValue::from_static("invalid")),
            );
            response
                .headers_mut()
                .insert("cache-control", HeaderValue::from_static("no-store"));
            response
        }
        Err(error) => {
            tracing::warn!(error = %error, "a browser client secret was not minted");
            problem(
                StatusCode::SERVICE_UNAVAILABLE,
                ProblemCode::AuthenticationUnavailable,
                path,
                &id,
            )
        }
    }
}

/// How a request was let in.
pub(crate) enum Credential {
    /// A gateway key, from a server (no `Origin`).
    Key(VerifiedIdentity),
    /// A browser client secret, from its page: the end user is the
    /// secret's.
    Secret(VerifiedIdentity),
}

/// The bearer credential in `headers` (`Authorization: Bearer`), if any.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get("authorization")?.to_str().ok()?;
    let (scheme, token) = value.split_once(char::is_whitespace)?;
    scheme
        .eq_ignore_ascii_case("Bearer")
        .then_some(token.trim())
}

/// Authenticates a request to `alias` (`None` for one naming no alias):
/// a browser client secret for that alias, from its origin; else, with no
/// `Origin`, a key with one of `scopes`. A key from a page is refused.
pub(crate) async fn authenticate_browser(
    state: &AppState,
    headers: &HeaderMap,
    alias: Option<&str>,
    scopes: &[ApiKeyScope],
    id: &str,
    path: &str,
) -> Result<Credential, Response> {
    super::inference::admission_constraints(headers, path, id)?;
    let Some(token) = bearer(headers).filter(|token| token.starts_with(SECRET_PREFIX)) else {
        if headers.contains_key(ORIGIN) {
            return Err(refused(
                "a web page may not send a gateway API key: have its server mint a browser client secret",
                path,
                id,
            ));
        }
        return authenticate(state, headers, scopes, id, path)
            .await
            .map(Credential::Key);
    };
    let secret = browser_secret(state, headers, token, scopes, id, path).await?;
    if alias != Some(secret.alias.as_str()) {
        return Err(alias_refused(path, id));
    }
    Ok(Credential::Secret(secret.identity))
}

/// The refusal of a browser client secret for another alias than the one
/// a request names.
pub(crate) fn alias_refused(path: &str, id: &str) -> Response {
    refused(
        "this browser client secret is for another model alias",
        path,
        id,
    )
}

/// The browser client secret `token`, checked for the request's `headers`:
/// valid, sent from the origin it was minted for (minted without one, from
/// a request with no `Origin`), with one of `scopes`, and no end user
/// header. Its alias is the caller's to check.
pub(crate) async fn browser_secret(
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
    scopes: &[ApiKeyScope],
    id: &str,
    path: &str,
) -> Result<BrowserSecret, Response> {
    let origin = headers.get(ORIGIN).and_then(|value| value.to_str().ok());
    let secret = match state.browser_secrets().find(token).await {
        Ok(Some(secret)) => secret,
        Ok(None) => return Err(unauthorized(ProblemCode::InvalidApiKey, path, id)),
        Err(error) => {
            tracing::warn!(error = %error, "a browser client secret could not be checked");
            return Err(problem(
                StatusCode::SERVICE_UNAVAILABLE,
                ProblemCode::AuthenticationUnavailable,
                path,
                id,
            ));
        }
    };
    match (&secret.origin, origin) {
        (Some(bound), Some(origin)) if bound == origin => {}
        (None, None) => {}
        (Some(_), _) => {
            return Err(refused(
                "this browser client secret is for another origin, or the request carries none",
                path,
                id,
            ));
        }
        (None, Some(_)) => {
            return Err(refused(
                "this browser client secret was minted without an origin: only a request carrying no Origin (a server's) may send it",
                path,
                id,
            ));
        }
    }
    if !scopes
        .iter()
        .any(|scope| secret.identity.scopes.contains(scope))
    {
        return Err(problem(
            StatusCode::FORBIDDEN,
            ProblemCode::InsufficientScope,
            path,
            id,
        ));
    }
    if headers.contains_key(crate::domain::end_user::END_USER_HEADER) {
        return Err(refused(
            "a browser client secret's end user is the one it was minted for: send no Gateway-End-User",
            path,
            id,
        ));
    }
    Ok(secret)
}

/// The answer to a CORS preflight from `headers`' origin: the methods and
/// the headers it asks for (Google's SDKs send `x-goog-api-key` and
/// `x-goog-api-client`), cached ten minutes. `None` when it is not one.
pub(crate) fn preflight(headers: &HeaderMap) -> Option<Response> {
    let origin = headers.get(ORIGIN)?.clone();
    let mut response = StatusCode::NO_CONTENT.into_response();
    let out = response.headers_mut();
    out.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    out.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST"),
    );
    let asked = headers
        .get(ACCESS_CONTROL_REQUEST_HEADERS)
        .and_then(|value| value.to_str().ok())
        .filter(|value| {
            value
                .split(',')
                .all(|name| !name.trim().is_empty() && name.trim().bytes().all(is_token_byte))
        })
        .and_then(|value| HeaderValue::from_str(value).ok());
    out.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        asked.unwrap_or_else(|| {
            HeaderValue::from_static(
                "authorization, content-type, x-goog-api-key, x-goog-api-client",
            )
        }),
    );
    out.insert(ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
    out.insert(
        VARY,
        HeaderValue::from_static("Origin, Access-Control-Request-Headers"),
    );
    Some(response)
}

/// A header name's characters (RFC 9110 `tchar`).
fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

/// Lets `origin`'s page read `response`: its own call's answer, success or
/// refusal, with the request id and any retry hint.
pub(crate) fn allow_origin(response: &mut Response, origin: HeaderValue) {
    let out = response.headers_mut();
    out.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    out.insert(
        ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("x-request-id, retry-after"),
    );
    out.append(VARY, HeaderValue::from_static("Origin"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_origin_is_taken_only_as_a_browser_writes_it() {
        for origin in [
            "https://app.example.com",
            "http://localhost:5173",
            "https://app.example.com:8443",
        ] {
            assert_eq!(web_origin(origin).as_deref(), Some(origin), "{origin}");
        }
        for origin in [
            "https://app.example.com/",
            "https://app.example.com/page",
            "https://App.Example.com",
            "https://app.example.com:443",
            "https://user@app.example.com",
            "ftp://app.example.com",
            "file:///index.html",
            "app.example.com",
            "null",
            "",
        ] {
            assert_eq!(web_origin(origin), None, "{origin}");
        }
    }

    #[test]
    fn a_preflight_allows_what_it_asks_for_from_its_origin() {
        let mut headers = HeaderMap::new();
        assert!(preflight(&headers).is_none());
        headers.insert(ORIGIN, HeaderValue::from_static("https://app.example"));
        headers.insert(
            ACCESS_CONTROL_REQUEST_HEADERS,
            HeaderValue::from_static("content-type, x-goog-api-key"),
        );
        let response = preflight(&headers).unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let out = response.headers();
        assert_eq!(out[ACCESS_CONTROL_ALLOW_ORIGIN], "https://app.example");
        assert_eq!(
            out[ACCESS_CONTROL_ALLOW_HEADERS],
            "content-type, x-goog-api-key"
        );
        assert_eq!(out[ACCESS_CONTROL_ALLOW_METHODS], "GET, POST");
        headers.insert(
            ACCESS_CONTROL_REQUEST_HEADERS,
            HeaderValue::from_static("bad header"),
        );
        let response = preflight(&headers).unwrap();
        assert_eq!(
            response.headers()[ACCESS_CONTROL_ALLOW_HEADERS],
            "authorization, content-type, x-goog-api-key, x-goog-api-client"
        );
    }
}
