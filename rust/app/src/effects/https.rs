//! TLS for the front door's outgoing HTTPS calls (Moyasar, Sentry, Google), as Ruby's Net::HTTP
//! sets it up with `use_ssl: true` and nothing else: OpenSSL's default CA store, the peer and its
//! host name verified, no ALPN, no session resumption; rustls with ring (no OpenSSL, no aws-lc).

/// OpenSSL's default store, as Net::HTTP trusts it with no `ca_file`: `SSL_CERT_FILE` and
/// `SSL_CERT_DIR`, else the system's bundle (`rustls-native-certs` reads the same places). A
/// certificate it cannot read is skipped, as OpenSSL skips it.
pub fn native_roots() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    let found = rustls_native_certs::load_native_certs();
    for why in &found.errors {
        eprintln!("front door: the CA store: {why}");
    }
    roots.add_parsable_certificates(found.certs);
    roots
}

/// TLS as Net::HTTP sets it up with `use_ssl: true` and nothing else: the peer and its host name
/// verified against `roots`, no ALPN, a fresh session every time (each `Net::HTTP.start` is a new
/// connection object). TLS 1.2 and 1.3 through rustls and ring.
pub fn tls_config(roots: rustls::RootCertStore) -> rustls::ClientConfig {
    // ring, not aws-lc (no OpenSSL, no cmake); rustls marks it deprecated for having no
    // post-quantum key exchange, which the image's OpenSSL 3.0 does not offer either.
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports TLS 1.2 and 1.3")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.resumption = rustls::client::Resumption::disabled();
    config
}
