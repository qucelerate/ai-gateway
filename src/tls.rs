//! The rustls crypto provider every TLS endpoint of the gateway uses: the
//! listeners, outbound provider connections, PostgreSQL, realtime
//! WebSockets and `doctor`.
//!
//! aws-lc-rs, with the hybrid post-quantum key exchange X25519MLKEM768
//! offered first (D-051). A peer that doesn't support it negotiates
//! X25519 or a NIST curve as before.

use std::sync::Once;

/// The aws-lc-rs provider, preferring X25519MLKEM768.
pub fn crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

/// Installs [`crypto_provider`] as the process default, once. reqwest
/// (built without a provider of its own) and other libraries that build
/// their own TLS configuration use the process default.
pub fn install_default() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        // Err means a library installed another default first. It stays
        // (it can't be replaced), so say so: that provider may lack the
        // post-quantum key exchange.
        if crypto_provider().install_default().is_err() {
            tracing::warn!(
                "a rustls crypto provider was installed before the gateway's; \
                 clients that use the process default use that one (D-051)"
            );
        }
    });
}

/// A reqwest client builder whose TLS uses [`crypto_provider`]. Every
/// outbound HTTP client starts here: `reqwest::Client::builder` and
/// `reqwest::Client::new` are disallowed (clippy.toml), because without a
/// provider installed reqwest panics when it builds the client.
#[allow(clippy::disallowed_methods)]
pub fn http_client_builder() -> reqwest::ClientBuilder {
    install_default();
    reqwest::Client::builder()
}

/// A reqwest client with default settings, as `reqwest::Client::new`
/// gives, using [`crypto_provider`].
pub fn http_client() -> reqwest::Client {
    http_client_builder()
        .build()
        .expect("a default HTTP client builds")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::NamedGroup;

    #[test]
    fn the_post_quantum_key_exchange_is_offered_first() {
        let groups: Vec<NamedGroup> = crypto_provider()
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect();
        assert_eq!(groups.first(), Some(&NamedGroup::X25519MLKEM768));
        assert!(groups.contains(&NamedGroup::X25519), "classical fallback");
    }

    #[test]
    fn an_http_client_builds_with_the_provider() {
        http_client();
        http_client();
    }
}
