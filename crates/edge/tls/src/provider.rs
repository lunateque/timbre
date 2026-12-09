//! Cryptographic provider selection and post-quantum cipher/group ordering
//! (`graviola` on AVX2/ARMv8-CE with automatic `aws-lc-rs` fallback,
//! `X25519MLKEM768` first, 256-bit suites prioritized).

use crate::config::{PqKxPolicy, TlsMinVersion, TlsProviderChoice};
use crate::failures::TlsFailure;
use crate::log_events;
use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use rustls::{CipherSuite, NamedGroup, SupportedCipherSuite};
use std::sync::Arc;
use timbre_kernel::{Ctx, Fallible, log};

/// A configured `rustls` crypto provider together with audit metadata.
#[derive(Clone)]
pub struct SelectedProvider {
    /// Stable provider label (`"graviola"` or `"aws-lc-rs"`).
    pub name: &'static str,
    /// Configured `CryptoProvider` with reordered PQ key-exchange groups and
    /// 256-bit-first cipher suites.
    pub provider: Arc<CryptoProvider>,
    /// Whether the running CPU provides hardware AES acceleration.
    pub hardware_aes: bool,
    /// Names of active key-exchange groups in wire priority order.
    pub groups: Vec<&'static str>,
    /// Name of the top-priority TLS 1.3 cipher suite.
    pub top_suite: &'static str,
}

/// Whether this CPU satisfies every hardware instruction requirement of
/// `graviola` (`x86_64`: `aes+pclmulqdq+bmi1+bmi2+adx+avx+avx2`; `aarch64`:
/// `neon+aes+pmull+sha2`).
#[must_use]
pub fn graviola_cpu_supported() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("aes")
            && std::arch::is_x86_feature_detected!("pclmulqdq")
            && std::arch::is_x86_feature_detected!("bmi1")
            && std::arch::is_x86_feature_detected!("bmi2")
            && std::arch::is_x86_feature_detected!("adx")
            && std::arch::is_x86_feature_detected!("avx")
            && std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(target_arch = "aarch64")]
    {
        std::arch::is_aarch64_feature_detected!("neon")
            && std::arch::is_aarch64_feature_detected!("aes")
            && std::arch::is_aarch64_feature_detected!("pmull")
            && std::arch::is_aarch64_feature_detected!("sha2")
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        false
    }
}

/// Whether this CPU provides hardware AES acceleration (`AES-NI`/`PCLMUL` on
/// x86, `AES`/`PMULL` on `ARMv8`). When false, `ChaCha20-Poly1305` is ordered
/// ahead of `AES-256-GCM`.
#[must_use]
pub fn has_hardware_aes() -> bool {
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    {
        std::arch::is_x86_feature_detected!("aes")
            && std::arch::is_x86_feature_detected!("pclmulqdq")
    }
    #[cfg(target_arch = "aarch64")]
    {
        std::arch::is_aarch64_feature_detected!("aes")
            && std::arch::is_aarch64_feature_detected!("pmull")
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64")))]
    {
        false
    }
}

/// Whether `group` is an approved hybrid post-quantum key-exchange group.
#[must_use]
pub const fn is_pq_group(group: NamedGroup) -> bool {
    matches!(
        group,
        NamedGroup::X25519MLKEM768 | NamedGroup::secp256r1MLKEM768
    )
}

/// Select and configure the TLS crypto provider (`graviola` on AVX2/ARMv8-CE
/// with `aws-lc-rs` fallback) and log `tls.provider_selected`.
///
/// # Errors
/// Returns `tls.invalid_config` or `tls.provider_unavailable` if the requested
/// provider or policy combination is unsupported.
pub fn select_provider(
    ctx: &Ctx,
    choice: TlsProviderChoice,
    pq_kx: PqKxPolicy,
    min_version: TlsMinVersion,
) -> Fallible<SelectedProvider> {
    let selected = build_provider_for(
        choice,
        pq_kx,
        min_version,
        has_hardware_aes(),
        graviola_cpu_supported(),
    )?;
    let groups_csv = selected.groups.join(",");
    let pq_label = match pq_kx {
        PqKxPolicy::Prefer => "prefer",
        PqKxPolicy::Require => "require",
    };
    let ver_label = match min_version {
        TlsMinVersion::Tls13 => "1.3",
        TlsMinVersion::Tls12 => "1.2",
    };
    log!(
        ctx,
        info,
        log_events::PROVIDER_SELECTED,
        provider = selected.name,
        pq_kx = pq_label,
        min_version = ver_label,
        hardware_aes = selected.hardware_aes,
        groups = groups_csv.as_str(),
        top_suite = selected.top_suite,
    );
    Ok(selected)
}

/// Build a dedicated ACME/challenge provider (`Prefer` PQ + TLS 1.2/1.3 AEAD)
/// so strict inbound HTTPS policies (`pq_kx = "require"`, `min_version = "1.3"`)
/// never block ACME CA directory calls or RFC 8737 validation crawlers.
pub(crate) fn build_acme_provider(choice: TlsProviderChoice) -> Fallible<Arc<CryptoProvider>> {
    let selected = build_provider_for(
        choice,
        PqKxPolicy::Prefer,
        TlsMinVersion::Tls12,
        has_hardware_aes(),
        graviola_cpu_supported(),
    )?;
    Ok(selected.provider)
}

/// Derive a TLS 1.3 hybrid-PQ-only copy of `provider` so `LazyConfigAcceptor`
/// enforces server-side `X25519MLKEM768` preference even when a client lists
/// classical groups first in `supported_groups`.
pub(crate) fn restrict_to_pq(provider: &CryptoProvider) -> Option<Arc<CryptoProvider>> {
    let mut pq_only = provider.clone();
    pq_only.kx_groups = order_kx_groups(&pq_only.kx_groups, PqKxPolicy::Require).ok()?;
    pq_only.cipher_suites.retain(|s| {
        matches!(
            s.suite(),
            CipherSuite::TLS13_AES_256_GCM_SHA384
                | CipherSuite::TLS13_CHACHA20_POLY1305_SHA256
                | CipherSuite::TLS13_AES_128_GCM_SHA256
        )
    });
    if pq_only.cipher_suites.is_empty() {
        return None;
    }
    Some(Arc::new(pq_only))
}

/// Build a configured `SelectedProvider` with explicit CPU capability flags
/// (separated for deterministic unit testing of provider fallback and suite order).
pub(crate) fn build_provider_for(
    choice: TlsProviderChoice,
    pq_kx: PqKxPolicy,
    min_version: TlsMinVersion,
    hardware_aes: bool,
    graviola_supported: bool,
) -> Fallible<SelectedProvider> {
    if pq_kx == PqKxPolicy::Require && min_version == TlsMinVersion::Tls12 {
        return Err(TlsFailure::InvalidConfig {
            reason: "`pq_kx = \"require\"` requires `min_version = \"1.3\"`".to_owned(),
        }
        .boxed());
    }
    let (name, mut provider) = raw_provider(choice, graviola_supported)?;
    provider.kx_groups = order_kx_groups(&provider.kx_groups, pq_kx)?;
    provider.cipher_suites =
        order_cipher_suites(&provider.cipher_suites, min_version, hardware_aes)?;
    let groups = provider
        .kx_groups
        .iter()
        .map(|g| group_label(g.name()))
        .collect();
    let top_suite = provider
        .cipher_suites
        .first()
        .map_or("unknown", |s| suite_label(s.suite()));
    Ok(SelectedProvider {
        name,
        provider: Arc::new(provider),
        hardware_aes,
        groups,
        top_suite,
    })
}

fn raw_provider(
    choice: TlsProviderChoice,
    graviola_supported: bool,
) -> Fallible<(&'static str, CryptoProvider)> {
    match choice {
        TlsProviderChoice::Auto => {
            #[cfg(feature = "graviola")]
            if graviola_supported {
                return Ok(("graviola", rustls_graviola::default_provider()));
            }
            #[cfg(feature = "aws-lc-rs")]
            {
                Ok(("aws-lc-rs", rustls::crypto::aws_lc_rs::default_provider()))
            }
            #[cfg(not(feature = "aws-lc-rs"))]
            {
                Err(unavailable(
                    "no compatible TLS crypto provider is compiled for this CPU",
                ))
            }
        }
        TlsProviderChoice::Graviola => {
            #[cfg(feature = "graviola")]
            {
                if !graviola_supported {
                    return Err(unavailable(
                        "`provider = \"graviola\"` requires AVX2/ADX/BMI1/BMI2/AES/PCLMUL (x86_64) or NEON/AES/PMULL/SHA2 (aarch64); use `auto` or `aws-lc-rs`",
                    ));
                }
                Ok(("graviola", rustls_graviola::default_provider()))
            }
            #[cfg(not(feature = "graviola"))]
            {
                let _ = graviola_supported;
                Err(unavailable(
                    "`provider = \"graviola\"` was requested but the `graviola` feature is not compiled in",
                ))
            }
        }
        TlsProviderChoice::AwsLcRs => {
            #[cfg(feature = "aws-lc-rs")]
            {
                Ok(("aws-lc-rs", rustls::crypto::aws_lc_rs::default_provider()))
            }
            #[cfg(not(feature = "aws-lc-rs"))]
            Err(unavailable(
                "`provider = \"aws-lc-rs\"` was requested but the `aws-lc-rs` feature is not compiled in",
            ))
        }
    }
}

fn order_kx_groups(
    available: &[&'static dyn SupportedKxGroup],
    pq_kx: PqKxPolicy,
) -> Fallible<Vec<&'static dyn SupportedKxGroup>> {
    let mut pq = Vec::new();
    let mut classical = Vec::new();
    for &group in available {
        if is_pq_group(group.name()) {
            if group.name() == NamedGroup::X25519MLKEM768 {
                pq.insert(0, group);
            } else {
                pq.push(group);
            }
        } else {
            classical.push(group);
        }
    }
    if pq.is_empty() {
        return Err(unavailable(
            "selected TLS provider does not support hybrid post-quantum key exchange (X25519MLKEM768)",
        ));
    }
    if pq_kx == PqKxPolicy::Prefer {
        pq.extend(classical);
    }
    Ok(pq)
}

fn order_cipher_suites(
    available: &[SupportedCipherSuite],
    min_version: TlsMinVersion,
    hardware_aes: bool,
) -> Fallible<Vec<SupportedCipherSuite>> {
    let tls13_order: [CipherSuite; 3] = if hardware_aes {
        [
            CipherSuite::TLS13_AES_256_GCM_SHA384,
            CipherSuite::TLS13_CHACHA20_POLY1305_SHA256,
            CipherSuite::TLS13_AES_128_GCM_SHA256,
        ]
    } else {
        [
            CipherSuite::TLS13_CHACHA20_POLY1305_SHA256,
            CipherSuite::TLS13_AES_256_GCM_SHA384,
            CipherSuite::TLS13_AES_128_GCM_SHA256,
        ]
    };
    let tls12_order: [CipherSuite; 6] = if hardware_aes {
        [
            CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
            CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
            CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
            CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
            CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
            CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
        ]
    } else {
        [
            CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
            CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
            CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
            CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
            CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
            CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
        ]
    };

    let mut out = Vec::new();
    for want in tls13_order {
        if let Some(&suite) = available.iter().find(|s| s.suite() == want) {
            out.push(suite);
        }
    }
    if min_version == TlsMinVersion::Tls12 {
        for want in tls12_order {
            if let Some(&suite) = available.iter().find(|s| s.suite() == want) {
                out.push(suite);
            }
        }
    }
    if out.is_empty() {
        return Err(unavailable(
            "selected TLS provider has no usable TLS 1.3 cipher suites",
        ));
    }
    Ok(out)
}

const fn group_label(group: NamedGroup) -> &'static str {
    match group {
        NamedGroup::X25519MLKEM768 => "X25519MLKEM768",
        NamedGroup::X25519 => "X25519",
        NamedGroup::secp256r1 => "secp256r1",
        NamedGroup::secp384r1 => "secp384r1",
        NamedGroup::secp521r1 => "secp521r1",
        _ => "other",
    }
}

const fn suite_label(suite: CipherSuite) -> &'static str {
    match suite {
        CipherSuite::TLS13_AES_256_GCM_SHA384 => "TLS13_AES_256_GCM_SHA384",
        CipherSuite::TLS13_CHACHA20_POLY1305_SHA256 => "TLS13_CHACHA20_POLY1305_SHA256",
        CipherSuite::TLS13_AES_128_GCM_SHA256 => "TLS13_AES_128_GCM_SHA256",
        _ => "other",
    }
}

fn unavailable(reason: &str) -> Box<dyn timbre_kernel::Failure> {
    TlsFailure::ProviderUnavailable {
        reason: reason.to_owned(),
    }
    .boxed()
}

#[cfg(test)]
mod tests;
