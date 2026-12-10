//! The rustls crypto provider every TLS endpoint of the gateway uses:
//! the listeners, outbound provider connections and `doctor`.

/// The *ring* provider. rustls 0.23.48 deprecates it because *ring* has no
/// post-quantum key exchange. Moving to aws-lc-rs is an open decision, so
/// the deprecation is allowed here, in one place.
#[allow(deprecated)]
pub fn crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}
