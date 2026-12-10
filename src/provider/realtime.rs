//! The upstream side of a realtime session (D-039): a WebSocket to OpenAI's
//! or Azure OpenAI's Realtime API, over rustls (aws-lc-rs, D-051) with webpki trust
//! roots, carrying OpenAI Realtime events as text frames.
//!
//! The adapters only open the socket, with the deployment's credential and
//! model; the session (`application::realtime`) reads and forwards every
//! event. Providers that speak another protocol (Gemini Live, Amazon Nova
//! Sonic) are translated to OpenAI's GA events by a [`bridge`], so the
//! session reads them alike.

pub(crate) mod bridge;
pub(crate) mod ga;
pub(crate) mod pcm;

use std::{fmt, pin::Pin, sync::Arc, time::Duration};

use futures::{Sink, SinkExt, Stream, StreamExt};
use tokio_tungstenite::tungstenite::{
    self, Message,
    client::IntoClientRequest,
    http::{HeaderName, HeaderValue, StatusCode},
    protocol::{CloseFrame, WebSocketConfig, frame::coding::CloseCode},
};
use url::Url;

use crate::domain::inference::{ProviderError, ProviderErrorCategory};

/// The largest event an upstream may send: a `response.done` carries the
/// whole response's items, transcripts included, and audio deltas come in
/// chunks well under this.
pub(crate) const MAX_UPSTREAM_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// One frame of a realtime session, either way: a text event, or the
/// socket's close with its code and reason.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RealtimeFrame {
    Text(String),
    Close(Option<(u16, String)>),
}

pub type RealtimeSender = Pin<Box<dyn Sink<RealtimeFrame, Error = ProviderError> + Send>>;
pub type RealtimeReceiver =
    Pin<Box<dyn Stream<Item = Result<RealtimeFrame, ProviderError>> + Send>>;

/// An open upstream realtime session.
pub struct RealtimeConnection {
    pub sender: RealtimeSender,
    pub receiver: RealtimeReceiver,
    /// The wire dialect the provider speaks.
    pub dialect: crate::domain::realtime::Dialect,
    /// The provider's id for the handshake, where it sent one.
    pub provider_request_id: Option<String>,
}

impl fmt::Debug for RealtimeConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RealtimeConnection")
            .field("provider_request_id", &self.provider_request_id)
            .field("dialect", &self.dialect)
            .finish_non_exhaustive()
    }
}

/// `base` (an `http(s)` API base such as `https://api.openai.com/v1/`) as
/// the WebSocket URL of `path` under it: `wss` for `https`, `ws` for `http`.
pub(crate) fn websocket_url(base: &Url, path: &str) -> Result<Url, ProviderError> {
    let mut url = base.join(path).map_err(|_| internal())?;
    let scheme = match url.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        _ => return Err(internal()),
    };
    url.set_scheme(scheme).map_err(|_| internal())?;
    Ok(url)
}

/// The TLS configuration every upstream realtime socket uses: aws-lc-rs (D-051), the
/// webpki roots, no client certificate.
fn tls() -> Result<Arc<rustls::ClientConfig>, ProviderError> {
    static CONFIG: std::sync::OnceLock<Option<Arc<rustls::ClientConfig>>> =
        std::sync::OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            rustls::ClientConfig::builder_with_provider(Arc::new(crate::tls::crypto_provider()))
                .with_safe_default_protocol_versions()
                .ok()
                .map(|builder| {
                    Arc::new(builder.with_root_certificates(roots).with_no_client_auth())
                })
        })
        .clone()
        .ok_or_else(internal)
}

/// An open WebSocket to a provider.
pub(crate) type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Opens a WebSocket to `url` with `headers` (the credential), the
/// handshake bounded by `timeout`: the socket and the provider's request id.
/// A refused handshake is an error with the provider's status and request
/// id; a connection never opened was not sent.
pub(crate) async fn open_socket(
    provider: &'static str,
    url: Url,
    headers: Vec<(HeaderName, HeaderValue)>,
    timeout: Duration,
) -> Result<(Socket, Option<String>), ProviderError> {
    let mut request = url.as_str().into_client_request().map_err(|_| internal())?;
    for (name, value) in headers {
        request.headers_mut().insert(name, value);
    }
    let connector = if url.scheme() == "wss" {
        tokio_tungstenite::Connector::Rustls(tls()?)
    } else {
        tokio_tungstenite::Connector::Plain
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_UPSTREAM_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_UPSTREAM_MESSAGE_BYTES));
    let connected = tokio::time::timeout(
        timeout,
        tokio_tungstenite::connect_async_tls_with_config(
            request,
            Some(config),
            true,
            Some(connector),
        ),
    )
    .await
    .map_err(|_| ProviderError::not_sent(ProviderErrorCategory::Timeout).with_provider(provider))?;
    let (socket, response) = connected.map_err(|error| handshake_error(provider, error))?;
    let provider_request_id = response
        .headers()
        .get("x-request-id")
        .or_else(|| response.headers().get("apim-request-id"))
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    Ok((socket, provider_request_id))
}

/// Opens a realtime WebSocket to `url` with `headers` (the credential), the
/// handshake bounded by `timeout`, carrying OpenAI Realtime events in
/// `dialect`.
pub(crate) async fn connect(
    provider: &'static str,
    url: Url,
    headers: Vec<(HeaderName, HeaderValue)>,
    timeout: Duration,
    dialect: crate::domain::realtime::Dialect,
) -> Result<RealtimeConnection, ProviderError> {
    let (socket, provider_request_id) = open_socket(provider, url, headers, timeout).await?;
    let (sink, stream) = socket.split();
    let sender = sink
        .sink_map_err(move |_| unavailable(provider))
        .with(|frame: RealtimeFrame| {
            futures::future::ready(Ok::<Message, ProviderError>(match frame {
                RealtimeFrame::Text(text) => Message::text(text),
                RealtimeFrame::Close(close) => {
                    Message::Close(close.map(|(code, reason)| CloseFrame {
                        code: CloseCode::from(code),
                        reason: reason.into(),
                    }))
                }
            }))
        });
    let receiver = stream.filter_map(move |message| {
        futures::future::ready(match message {
            Ok(Message::Text(text)) => Some(Ok(RealtimeFrame::Text(text.as_str().to_owned()))),
            Ok(Message::Close(close)) => {
                Some(Ok(RealtimeFrame::Close(close.map(|frame| {
                    (u16::from(frame.code), frame.reason.as_str().to_owned())
                }))))
            }
            // Realtime events are JSON text; binary frames carry nothing the
            // protocol defines, and pings are answered by the socket.
            Ok(Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {
                None
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                Some(Ok(RealtimeFrame::Close(None)))
            }
            Err(_) => Some(Err(unavailable(provider))),
        })
    });
    Ok(RealtimeConnection {
        sender: Box::pin(sender),
        receiver: Box::pin(receiver),
        dialect,
        provider_request_id,
    })
}

/// A failed handshake: the provider's refusal (its status, request id and
/// wait), or a connection that never opened.
fn handshake_error(provider: &'static str, error: tungstenite::Error) -> ProviderError {
    match error {
        tungstenite::Error::Http(response) => {
            let status = response.status();
            let headers = response.headers();
            let request_id = headers
                .get("x-request-id")
                .or_else(|| headers.get("apim-request-id"))
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let retry_after = headers
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            ProviderError::from_parts(
                category_for_status(status),
                Some(provider.to_owned()),
                request_id,
                Some(status.as_u16()),
                None,
                retry_after,
                None,
            )
            .unwrap_or_else(|_| ProviderError::new(ProviderErrorCategory::Protocol))
        }
        tungstenite::Error::Io(_) | tungstenite::Error::Tls(_) => {
            ProviderError::not_sent(ProviderErrorCategory::Unavailable).with_provider(provider)
        }
        _ => ProviderError::new(ProviderErrorCategory::Protocol).with_provider(provider),
    }
}

fn category_for_status(status: StatusCode) -> ProviderErrorCategory {
    match status {
        StatusCode::UNAUTHORIZED => ProviderErrorCategory::Authentication,
        StatusCode::FORBIDDEN => ProviderErrorCategory::Authorization,
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => {
            ProviderErrorCategory::InvalidRequest
        }
        StatusCode::TOO_MANY_REQUESTS => ProviderErrorCategory::RateLimited,
        StatusCode::REQUEST_TIMEOUT => ProviderErrorCategory::Timeout,
        status if status.is_server_error() => ProviderErrorCategory::Unavailable,
        _ => ProviderErrorCategory::Provider,
    }
}

pub(crate) fn unavailable(provider: &'static str) -> ProviderError {
    ProviderError::new(ProviderErrorCategory::Unavailable).with_provider(provider)
}

fn internal() -> ProviderError {
    ProviderError::not_sent(ProviderErrorCategory::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_urls_take_the_secure_scheme_of_their_base() {
        let base = Url::parse("https://api.openai.com/v1/").unwrap();
        assert_eq!(
            websocket_url(&base, "realtime?model=gpt-realtime")
                .unwrap()
                .as_str(),
            "wss://api.openai.com/v1/realtime?model=gpt-realtime"
        );
        let local = Url::parse("http://127.0.0.1:9/v1/").unwrap();
        assert_eq!(
            websocket_url(&local, "realtime").unwrap().as_str(),
            "ws://127.0.0.1:9/v1/realtime"
        );
        let other = Url::parse("ftp://example.com/").unwrap();
        assert!(websocket_url(&other, "realtime").is_err());
    }

    #[test]
    fn a_refused_handshake_keeps_its_status() {
        assert_eq!(
            category_for_status(StatusCode::TOO_MANY_REQUESTS),
            ProviderErrorCategory::RateLimited
        );
        assert_eq!(
            category_for_status(StatusCode::UNAUTHORIZED),
            ProviderErrorCategory::Authentication
        );
        assert_eq!(
            category_for_status(StatusCode::BAD_GATEWAY),
            ProviderErrorCategory::Unavailable
        );
    }

    #[tokio::test]
    async fn a_connection_never_opened_was_not_sent() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let error = connect(
            "openai",
            Url::parse(&format!("ws://{address}/v1/realtime")).unwrap(),
            Vec::new(),
            Duration::from_secs(5),
            crate::domain::realtime::Dialect::Ga,
        )
        .await
        .unwrap_err();
        assert!(error.was_not_sent());
    }
}
