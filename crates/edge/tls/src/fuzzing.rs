//! Fuzzing entry points for X.509 DER validity parsing, PEM certificate chain
//! decoding, DNS validation, HTTP-01 request parsing, and `[tls]` config checks.

pub use crate::http_challenge::ParsedChallengeRequest;

use crate::config::TlsConfig;
use crate::x509::CertValidity;
use timbre_edge_config::Config;
use timbre_kernel::Fallible;

/// Parse `notBefore` and `notAfter` from untrusted DER bytes.
///
/// # Errors
/// Returns `tls.cert_invalid` on malformed DER or invalid timestamps.
pub fn parse_validity(der: &[u8]) -> Fallible<CertValidity> {
    crate::x509::parse_validity(der)
}

/// Parse PEM certificate blocks up to the chain length cap.
///
/// # Errors
/// Returns `tls.cert_invalid` on malformed PEM or oversized chains.
pub fn parse_pem_cert_count(pem: &[u8]) -> Fallible<usize> {
    crate::store::parse_pem_certs(pem).map(|certs| certs.len())
}

/// Validate a DNS hostname.
#[must_use]
pub fn is_valid_dns_name(host: &str) -> bool {
    crate::config::is_valid_dns_name(host)
}

/// Validate an RFC 8555 HTTP-01 token.
#[must_use]
pub fn is_valid_acme_token(token: &str) -> bool {
    crate::http_challenge::is_valid_acme_token(token)
}

/// Validate an HTTP-01 redirect target path.
#[must_use]
pub fn is_safe_redirect_target(target: &str) -> bool {
    crate::http_challenge::is_safe_redirect_target(target)
}

/// Parse an untrusted raw HTTP-01 request buffer.
#[must_use]
pub fn parse_http_challenge_request(raw: &[u8]) -> ParsedChallengeRequest<'_> {
    crate::http_challenge::parse_http_challenge_request(raw)
}

/// Parse and validate a `[tls]` TOML document without reading env vars.
///
/// # Errors
/// Returns `config.invalid` or `tls.invalid_config` on invalid TOML or settings.
pub fn validate_tls_config(toml_text: &str) -> Fallible<TlsConfig> {
    let cfg = Config::parse_str_without_env("<fuzz>", toml_text)?;
    TlsConfig::from_config(&cfg, "data")
}
