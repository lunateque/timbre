//! Fuzz target over `timbre-edge-tls`'s algorithm-agnostic X.509 DER validity
//! parser, PEM certificate chain counter, HTTP-01 wire parser, DNS/ACME string
//! validators and `[tls]` config validation.

use std::time::Duration;
use timbre_edge_tls::fuzzing::{
    ParsedChallengeRequest, is_safe_redirect_target, is_valid_acme_token, is_valid_dns_name,
    parse_http_challenge_request, parse_pem_cert_count, parse_validity, validate_tls_config,
};
use timbre_edge_tls::{PqKxPolicy, TlsMinVersion, TlsMode};

/// Exercise X.509 DER validity parsing, PEM chain decoding, HTTP-01 parsing,
/// and `[tls]` configuration validation against their security contracts.
///
/// # Panics
///
/// Panics if any contract invariant is violated:
/// - a parsed certificate validity has `not_after < not_before`, inconsistent
///   `remaining()`, or accepts truncated or suffixed DER bytes;
/// - a parsed PEM chain reports `0` or more than `16` certificates;
/// - an accepted HTTP-01 challenge token or redirect target contains forbidden
///   characters, open-redirect prefixes, or violates strict bounds;
/// - an accepted `[tls]` config violates `pq_kx=require` + TLS 1.3 or ACME
///   domain/directory constraints.
pub fn x509_validity(data: &[u8]) {
    if let Ok(validity) = parse_validity(data) {
        assert!(validity.not_after >= validity.not_before);
        assert_eq!(validity.remaining(validity.not_after), Duration::ZERO);
        let span = validity
            .not_after
            .duration_since(validity.not_before)
            .expect("ordered timestamps");
        assert_eq!(validity.remaining(validity.not_before), span);
        if let Some(truncated) = data.get(..data.len().saturating_sub(1)) {
            assert!(
                parse_validity(truncated).is_err(),
                "truncating a valid DER cert by 1 byte must fail"
            );
        }
        let mut with_trailing = Vec::with_capacity(data.len() + 1);
        with_trailing.extend_from_slice(data);
        with_trailing.push(0x00);
        assert!(
            parse_validity(&with_trailing).is_err(),
            "trailing bytes after a valid DER cert must fail"
        );
    }

    if let Ok(count) = parse_pem_cert_count(data) {
        assert!(
            (1..=16).contains(&count),
            "chain count out of range: {count}"
        );
    }

    match parse_http_challenge_request(data) {
        ParsedChallengeRequest::Challenge { token, .. } => {
            assert!(is_valid_acme_token(token));
            assert!(!token.contains("..") && !token.contains('/') && !token.contains('\\'));
        }
        ParsedChallengeRequest::Redirect(target) => {
            assert!(is_safe_redirect_target(target));
            assert!(target.starts_with('/') && !target.starts_with("//"));
            assert!(target.bytes().all(|b| b.is_ascii_graphic() && b != b'\\'));
        }
        ParsedChallengeRequest::NotFound
        | ParsedChallengeRequest::BadRequest
        | ParsedChallengeRequest::MethodNotAllowed
        | ParsedChallengeRequest::VersionNotSupported => {}
    }

    if let Ok(text) = std::str::from_utf8(data) {
        if is_valid_dns_name(text) {
            assert!(!text.is_empty() && text.len() <= 253);
            assert!(!text.contains('*') && !text.contains(".."));
            assert!(text.bytes().all(|b| b.is_ascii()));
        }
        if is_valid_acme_token(text) {
            assert!(!text.is_empty() && text.len() <= 128);
            assert!(!text.contains('/') && !text.contains('.'));
        }
        if is_safe_redirect_target(text) {
            assert!(text.starts_with('/') && !text.starts_with("//"));
            assert!(text.bytes().all(|b| b.is_ascii_graphic() && b != b'\\'));
        }
        if let Ok(cfg) = validate_tls_config(text)
            && cfg.enabled
        {
            if cfg.pq_kx == PqKxPolicy::Require {
                assert_eq!(cfg.min_version, TlsMinVersion::Tls13);
            }
            if cfg.mode == TlsMode::Acme {
                assert!(!cfg.domains.is_empty() && cfg.domains.len() <= 16);
                assert!(cfg.directory_url.starts_with("https://"));
                assert!(!cfg.directory_url.contains('@'));
                for dom in &cfg.domains {
                    assert_eq!(dom, &dom.to_ascii_lowercase());
                    assert!(is_valid_dns_name(dom) && dom.contains('.'));
                }
            }
        }
    }
}
