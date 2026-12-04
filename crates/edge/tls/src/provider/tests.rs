use super::*;
use crate::failures::{INVALID_CONFIG, PROVIDER_UNAVAILABLE};

#[test]
fn selects_graviola_or_fallback_and_enforces_pq_and_suite_order() {
    let supported = graviola_cpu_supported();
    let aes = build_provider_for(
        TlsProviderChoice::Auto,
        PqKxPolicy::Prefer,
        TlsMinVersion::Tls13,
        true,
        supported,
    )
    .expect("auto provider");
    assert_eq!(aes.groups.first().copied(), Some("X25519MLKEM768"));
    assert!(aes.groups.len() > 1, "prefer keeps classical fallback");
    assert_eq!(aes.top_suite, "TLS13_AES_256_GCM_SHA384");
    #[cfg(feature = "graviola")]
    if supported {
        assert_eq!(aes.name, "graviola");
        let explicit = build_provider_for(
            TlsProviderChoice::Graviola,
            PqKxPolicy::Require,
            TlsMinVersion::Tls13,
            false,
            true,
        )
        .expect("explicit graviola");
        assert_eq!(explicit.name, "graviola");
        assert_eq!(explicit.groups, vec!["X25519MLKEM768"]);
        assert_eq!(explicit.top_suite, "TLS13_CHACHA20_POLY1305_SHA256");
    }

    // Simulated older CPU: `Auto` falls back to `aws-lc-rs`, explicit `Graviola` fails.
    #[cfg(feature = "aws-lc-rs")]
    {
        let fallback = build_provider_for(
            TlsProviderChoice::Auto,
            PqKxPolicy::Prefer,
            TlsMinVersion::Tls13,
            false,
            false,
        )
        .expect("auto fallback to aws-lc-rs");
        assert_eq!(fallback.name, "aws-lc-rs");
        assert_eq!(fallback.groups.first().copied(), Some("X25519MLKEM768"));
        assert_eq!(fallback.top_suite, "TLS13_CHACHA20_POLY1305_SHA256");
    }
    let err = build_provider_for(
        TlsProviderChoice::Graviola,
        PqKxPolicy::Prefer,
        TlsMinVersion::Tls13,
        true,
        false,
    )
    .err()
    .expect("explicit graviola on unsupported CPU fails");
    assert_eq!(err.code(), PROVIDER_UNAVAILABLE);

    let bad_ver = build_provider_for(
        TlsProviderChoice::Auto,
        PqKxPolicy::Require,
        TlsMinVersion::Tls12,
        true,
        supported,
    )
    .err()
    .expect("require + tls 1.2 fails");
    assert_eq!(bad_ver.code(), INVALID_CONFIG);
    assert!(!is_pq_group(NamedGroup::MLKEM512));
    assert!(is_pq_group(NamedGroup::X25519MLKEM768));
}
