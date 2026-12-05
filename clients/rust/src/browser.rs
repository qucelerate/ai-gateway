//! Browser apps (D-042): minting a browser client secret, which a web page
//! sends as its key to call one model alias through the gateway's Gemini API
//! endpoints (with Google's `@google/genai` SDK), so the page never holds a
//! gateway key.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::client::{Client, RequestOptions, decode, request_id};
use crate::error::Error;

const CLIENT_SECRETS_PATH: &str = "/api/inference/v1/client_secrets";

/// A secret a web page sends as its key, from
/// [`Client::browser_client_secret`]. It is taken only from `origin`, only
/// for the alias `model`, until `expires_at`; with no `origin` (a server's
/// secret) only from requests that carry no `Origin` header. `Debug` never
/// prints the secret.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[non_exhaustive]
pub struct BrowserClientSecret {
    /// The secret (`gwbs_…`), shown once.
    pub value: String,
    /// When it expires, in Unix seconds.
    pub expires_at: i64,
    /// The model alias it is bound to.
    pub model: String,
    /// The origin it may be sent from; `None` for a server's secret. The
    /// field must be present (it may be `null`).
    #[serde(deserialize_with = "Option::deserialize")]
    pub origin: Option<String>,
    /// The `X-Request-Id` response header.
    #[serde(default, skip_deserializing)]
    pub request_id: Option<String>,
}

impl fmt::Debug for BrowserClientSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrowserClientSecret")
            .field("value", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("model", &self.model)
            .field("origin", &self.origin)
            .field("request_id", &self.request_id)
            .finish()
    }
}

#[derive(Serialize)]
struct ClientSecretRequest<'a> {
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_in: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<&'a str>,
}

impl Client {
    /// Mint a browser client secret (D-042) a web page at `origin` sends as
    /// its key to call the model alias `model` through the gateway's Gemini
    /// API endpoints. `origin` is the page's origin exactly as its browser
    /// sends it (`https://app.example.com`, `http://localhost:5173`: no path
    /// or trailing slash). `expires_in` is 60 to 3,600 seconds (the
    /// gateway's default is 600); `user` is the end user the page's calls are
    /// for, which the page cannot change. Fields left `None` are not sent.
    ///
    /// Call it from your server: a request carrying an `Origin` header fails
    /// with the problem `browser_credential_refused`. The call takes no
    /// `Idempotency-Key`. It is retried like every call, only when the
    /// gateway refused it before doing anything: a retried mint only makes
    /// another secret. A bad `origin` or `expires_in` fails with
    /// `invalid_request_body`, an alias the key may not call with
    /// `model_unavailable`.
    ///
    /// With `origin` `None` (not sent), the secret is a server's secret, for
    /// Gemini Live from Node, where the key goes in the URL: the gateway takes
    /// it only from requests that carry no `Origin` header.
    pub async fn browser_client_secret(
        &self,
        model: &str,
        origin: Option<&str>,
        expires_in: Option<u32>,
        user: Option<&str>,
    ) -> Result<BrowserClientSecret, Error> {
        let body = serde_json::to_vec(&ClientSecretRequest {
            model,
            origin,
            expires_in,
            user,
        })
        .map_err(|error| Error::Config(error.to_string()))?;
        let (headers, body) = self
            .plain(
                reqwest::Method::POST,
                CLIENT_SECRETS_PATH.into(),
                Some(("application/json".into(), body)),
                None,
                &RequestOptions::default(),
            )
            .await?;
        let mut secret: BrowserClientSecret = decode(&body)?;
        secret.request_id = request_id(&headers);
        Ok(secret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_the_secret() {
        let secret = BrowserClientSecret {
            value: "gwbs_secret".into(),
            expires_at: 1,
            model: "chat".into(),
            origin: Some("https://app.example.com".into()),
            request_id: None,
        };
        let printed = format!("{secret:?}");
        assert!(!printed.contains("gwbs_secret"));
        assert!(printed.contains("https://app.example.com"));
    }

    #[test]
    fn unset_fields_are_not_sent() {
        let body = serde_json::to_value(ClientSecretRequest {
            model: "chat",
            origin: Some("http://localhost:5173"),
            expires_in: None,
            user: None,
        })
        .unwrap();
        assert_eq!(
            body,
            serde_json::json!({"model": "chat", "origin": "http://localhost:5173"})
        );
        let body = serde_json::to_value(ClientSecretRequest {
            model: "chat",
            origin: Some("https://app.example.com"),
            expires_in: Some(900),
            user: Some("u-1"),
        })
        .unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "model": "chat",
                "origin": "https://app.example.com",
                "expires_in": 900,
                "user": "u-1"
            })
        );
    }

    #[test]
    fn a_secret_without_its_origin_is_refused() {
        let missing: Result<BrowserClientSecret, _> = serde_json::from_value(
            serde_json::json!({"value": "gwbs_x", "expires_at": 1, "model": "chat"}),
        );
        assert!(missing.is_err());
        let secret: BrowserClientSecret = serde_json::from_value(serde_json::json!({
            "value": "gwbs_x", "expires_at": 1, "model": "chat",
            "origin": "https://app.example.com", "unknown": true
        }))
        .unwrap();
        assert_eq!(secret.origin.as_deref(), Some("https://app.example.com"));
    }

    #[test]
    fn a_server_secret_sends_no_origin_and_takes_a_null_one() {
        let body = serde_json::to_value(ClientSecretRequest {
            model: "chat",
            origin: None,
            expires_in: Some(300),
            user: None,
        })
        .unwrap();
        assert_eq!(
            body,
            serde_json::json!({"model": "chat", "expires_in": 300})
        );
        let secret: BrowserClientSecret = serde_json::from_value(serde_json::json!({
            "value": "gwbs_x", "expires_at": 1, "model": "chat", "origin": null
        }))
        .unwrap();
        assert_eq!(secret.origin, None);
        assert_eq!(
            serde_json::to_value(&secret).unwrap()["origin"],
            serde_json::Value::Null
        );
    }
}
