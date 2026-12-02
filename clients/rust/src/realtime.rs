//! Realtime voice (D-039): minting client secrets and the WebSocket's URL,
//! headers and subprotocols. The session itself is OpenAI Realtime events as
//! JSON text frames over any WebSocket library; the README shows one with
//! `tokio-tungstenite`.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::client::{Client, RequestOptions, decode, request_id};
use crate::error::Error;

const REALTIME_PATH: &str = "/api/inference/v1/realtime";
const CLIENT_SECRETS_PATH: &str = "/api/inference/v1/realtime/client_secrets";
/// The subprotocol every realtime session may offer.
pub const REALTIME_SUBPROTOCOL: &str = "realtime";
/// The prefix of the subprotocol that carries a client secret.
pub const CLIENT_SECRET_SUBPROTOCOL_PREFIX: &str = "gateway-client-secret.";

/// A single-use secret that opens one realtime session, from
/// [`Client::realtime_client_secret`]. Hand `value` to the browser, which
/// offers [`realtime_subprotocols`] when it opens the socket. `Debug` never
/// prints the secret.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[non_exhaustive]
pub struct RealtimeClientSecret {
    /// The secret (`gwrt_…`), shown once.
    pub value: String,
    /// When it expires unused, in Unix seconds.
    pub expires_at: i64,
    /// The model alias it is bound to.
    pub model: String,
    /// The `X-Request-Id` response header.
    #[serde(default, skip_deserializing)]
    pub request_id: Option<String>,
}

impl fmt::Debug for RealtimeClientSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RealtimeClientSecret")
            .field("value", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("model", &self.model)
            .field("request_id", &self.request_id)
            .finish()
    }
}

#[derive(Serialize)]
struct ClientSecretRequest<'a> {
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_in: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<&'a str>,
}

/// The WebSocket subprotocols a browser (or any client without the API key)
/// offers to open a session with a client secret: `realtime` and
/// `gateway-client-secret.<secret>`. As one `Sec-WebSocket-Protocol` header,
/// join them with `", "`.
pub fn realtime_subprotocols(secret: &str) -> Vec<String> {
    vec![
        REALTIME_SUBPROTOCOL.to_owned(),
        format!("{CLIENT_SECRET_SUBPROTOCOL_PREFIX}{secret}"),
    ]
}

impl Client {
    /// Mint a single-use client secret for one realtime session on the
    /// model alias `model` (D-039), for a browser that cannot set headers on
    /// a WebSocket. `expires_in` is 10 to 600 seconds (the gateway's default
    /// is 60); `user` is the end user the session is for. Fields left `None`
    /// are not sent.
    ///
    /// The call takes no `Idempotency-Key`. It is retried like every call,
    /// only when the gateway refused it before doing anything: a retried mint
    /// only makes another secret, and an unused one expires. An alias with no
    /// realtime route fails with the problem `realtime_unsupported`.
    pub async fn realtime_client_secret(
        &self,
        model: &str,
        expires_in: Option<u32>,
        user: Option<&str>,
    ) -> Result<RealtimeClientSecret, Error> {
        let body = serde_json::to_vec(&ClientSecretRequest {
            model,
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
        let mut secret: RealtimeClientSecret = decode(&body)?;
        secret.request_id = request_id(&headers);
        Ok(secret)
    }

    /// The realtime WebSocket URL for the model alias `model`: the base URL
    /// with `https` as `wss` (`http` as `ws`), then
    /// `/api/inference/v1/realtime?model=<model>`.
    pub fn realtime_url(&self, model: &str) -> String {
        let base = self.base_url();
        let base = if let Some(rest) = base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            base.to_owned()
        };
        format!("{base}{REALTIME_PATH}?model={}", query_escape(model))
    }

    /// The headers a server opens a realtime session with: the API key as
    /// `Authorization: Bearer …`. Keep them on the server; a browser uses a
    /// client secret and [`realtime_subprotocols`] instead.
    pub fn realtime_headers(&self) -> Vec<(&'static str, String)> {
        vec![("Authorization", format!("Bearer {}", self.api_key()))]
    }
}

/// Percent-encode a query value: everything but RFC 3986's unreserved
/// characters.
fn query_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(base: &str) -> Client {
        Client::builder(base).api_key("gw_test").build().unwrap()
    }

    #[test]
    fn urls_swap_the_scheme_and_escape_the_alias() {
        assert_eq!(
            client("https://gateway.example.com/").realtime_url("voice"),
            "wss://gateway.example.com/api/inference/v1/realtime?model=voice"
        );
        assert_eq!(
            client("http://127.0.0.1:8080/prefix").realtime_url("my voice/1&x"),
            "ws://127.0.0.1:8080/prefix/api/inference/v1/realtime?model=my%20voice%2F1%26x"
        );
    }

    #[test]
    fn headers_and_subprotocols() {
        assert_eq!(
            client("https://g.example").realtime_headers(),
            vec![("Authorization", "Bearer gw_test".to_owned())]
        );
        assert_eq!(
            realtime_subprotocols("gwrt_abc"),
            vec!["realtime", "gateway-client-secret.gwrt_abc"]
        );
    }

    #[test]
    fn debug_never_prints_the_secret() {
        let secret = RealtimeClientSecret {
            value: "gwrt_secret".into(),
            expires_at: 1,
            model: "voice".into(),
            request_id: None,
        };
        assert!(!format!("{secret:?}").contains("gwrt_secret"));
    }

    #[test]
    fn unset_fields_are_not_sent() {
        let body = serde_json::to_value(ClientSecretRequest {
            model: "voice",
            expires_in: None,
            user: None,
        })
        .unwrap();
        assert_eq!(body, serde_json::json!({"model": "voice"}));
    }
}
