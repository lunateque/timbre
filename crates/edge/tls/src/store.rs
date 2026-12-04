//! Secure certificate/key PEM loading, atomic owner-only storage, cached
//! certificate metadata tracking, and bounded-lifetime self-signed generation.

pub(crate) mod io;

#[cfg(feature = "acme")]
use crate::config::TlsConfig;
use crate::failures::TlsFailure;
use crate::x509::{self, CertValidity};
use rustls::crypto::CryptoProvider;
use rustls::sign::CertifiedKey;
use rustls_pki_types::pem::PemObject as _;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
#[cfg(feature = "acme")]
use std::time::{Duration, SystemTime};
#[cfg(feature = "acme")]
use timbre_edge_crypto::ZeroizingBytes;
use timbre_kernel::{Ctx, Fallible};

/// Maximum certificates accepted in one PEM chain.
const MAX_CERT_CHAIN_LEN: usize = 16;
/// Validity lifetime of generated self-signed certificates (365 days, within
/// strict 398/825-day client policies).
#[cfg(feature = "acme")]
const SELF_SIGNED_LIFETIME: Duration = Duration::from_hours(365 * 24);
/// Clock-skew grace subtracted from `not_before` on generated certificates.
#[cfg(feature = "acme")]
const NOT_BEFORE_SKEW: Duration = Duration::from_mins(5);

/// Metadata recorded beside cached self-signed or ACME certificates so domain
/// or directory changes trigger immediate re-issuance instead of stale reuse.
#[cfg(feature = "acme")]
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CertMeta {
    pub(crate) directory_url: Option<String>,
    pub(crate) hosts: Vec<String>,
}

#[cfg(feature = "acme")]
impl CertMeta {
    pub(crate) fn new(directory_url: Option<&str>, hosts: &[String]) -> Self {
        let mut sorted: Vec<String> = hosts.iter().map(|h| h.to_ascii_lowercase()).collect();
        sorted.sort();
        sorted.dedup();
        Self {
            directory_url: directory_url.map(str::to_owned),
            hosts: sorted,
        }
    }

    pub(crate) fn matches_file(&self, meta_path: &Path) -> bool {
        let Ok(raw) = std::fs::read(meta_path) else {
            return false;
        };
        serde_json::from_slice::<Self>(&raw).is_ok_and(|saved| saved == *self)
    }

    pub(crate) fn write(&self, meta_path: &Path) -> Fallible {
        let bytes = serde_json::to_vec(self)
            .map_err(|err| cert_err(&format!("failed to encode cert metadata: {err}")))?;
        write_public_file(meta_path, &bytes)
    }
}

/// A validated certificate chain and matching private key ready for `rustls`.
#[derive(Clone)]
pub struct LoadedCert {
    /// Compiled `rustls` signing key and DER certificate chain.
    pub certified_key: Arc<CertifiedKey>,
    /// Parsed `notBefore` / `notAfter` validity window of the leaf certificate.
    pub validity: CertValidity,
    /// Full DER certificate chain bytes for exact reload change detection
    /// (including intermediate CA chain rotations).
    pub chain_der: Vec<Vec<u8>>,
}

/// Read, validate and compile a PEM certificate chain and private key from disk.
///
/// # Errors
/// Returns `tls.cert_invalid`, `tls.key_invalid`, or `tls.io_failed`.
pub(crate) fn load_pem_pair(
    ctx: &Ctx,
    provider: &CryptoProvider,
    cert_path: &Path,
    key_path: &Path,
    warned_permissive: &AtomicBool,
) -> Fallible<LoadedCert> {
    let cert_bytes = io::read_cert_file(cert_path)?;
    let key_bytes = io::read_key_file(ctx, key_path, warned_permissive)?;
    parse_pem_pair(provider, &cert_bytes, key_bytes.expose())
}

/// Parse PEM certificate chain bytes and private key bytes into a verified
/// [`LoadedCert`].
///
/// # Errors
/// Returns `tls.cert_invalid` or `tls.key_invalid` on malformed data or mismatch.
pub(crate) fn parse_pem_pair(
    provider: &CryptoProvider,
    cert_pem: &[u8],
    key_pem: &[u8],
) -> Fallible<LoadedCert> {
    let certs = parse_pem_certs(cert_pem)?;
    let leaf = certs
        .first()
        .ok_or_else(|| cert_err("certificate chain is empty"))?;
    let validity = x509::parse_validity(leaf.as_ref())?;
    let chain_der: Vec<Vec<u8>> = certs.iter().map(|c| c.as_ref().to_vec()).collect();
    let key = PrivateKeyDer::from_pem_slice(key_pem)
        .map_err(|_| key_err("private key PEM could not be decoded"))?;
    let certified = CertifiedKey::from_der(certs, key, provider)
        .map_err(|err| cert_err(&format!("certificate/key could not be loaded: {err}")))?;
    certified
        .keys_match()
        .map_err(|_| cert_err("private key does not match the leaf certificate public key"))?;
    Ok(LoadedCert {
        certified_key: Arc::new(certified),
        validity,
        chain_der,
    })
}

/// Parse up to [`MAX_CERT_CHAIN_LEN`] certificates from PEM bytes.
pub(crate) fn parse_pem_certs(cert_pem: &[u8]) -> Fallible<Vec<CertificateDer<'static>>> {
    let mut certs = Vec::new();
    for item in CertificateDer::pem_slice_iter(cert_pem) {
        if certs.len() >= MAX_CERT_CHAIN_LEN {
            return Err(cert_err("certificate chain exceeds 16 certificates"));
        }
        let cert = item.map_err(|_| cert_err("certificate PEM could not be decoded"))?;
        certs.push(cert);
    }
    if certs.is_empty() {
        return Err(cert_err("no PEM CERTIFICATE blocks found"));
    }
    Ok(certs)
}

/// Load a persisted self-signed certificate or generate and persist a fresh
/// ECDSA P-256 self-signed certificate covering `config.self_signed_hosts`.
#[cfg(feature = "acme")]
pub(crate) fn load_or_create_self_signed(
    ctx: &Ctx,
    provider: &CryptoProvider,
    config: &TlsConfig,
    warned_permissive: &AtomicBool,
) -> Fallible<LoadedCert> {
    let cert_path = config.state_dir.join("self-signed-cert.pem");
    let key_path = config.state_dir.join("self-signed-key.pem");
    let meta_path = config.state_dir.join("self-signed-cert.meta");
    let expected = CertMeta::new(None, &config.self_signed_hosts);
    let now = SystemTime::now();
    if cert_path.exists()
        && key_path.exists()
        && expected.matches_file(&meta_path)
        && let Ok(existing) = load_pem_pair(ctx, provider, &cert_path, &key_path, warned_permissive)
        && existing.validity.not_before <= now
        && existing.validity.remaining(now) > config.renew_before
    {
        return Ok(existing);
    }
    let (cert_pem, key_pem) =
        generate_self_signed_pem(&config.self_signed_hosts, SELF_SIGNED_LIFETIME)?;
    write_secret_file(&key_path, key_pem.expose())?;
    write_public_file(&cert_path, cert_pem.as_bytes())?;
    expected.write(&meta_path)?;
    parse_pem_pair(provider, cert_pem.as_bytes(), key_pem.expose())
}

/// Generate a fresh in-memory ECDSA P-256 self-signed certificate (also used as
/// a short-lived bootstrap cert while ACME obtains a real certificate).
#[cfg(feature = "acme")]
pub(crate) fn generate_ephemeral_self_signed(
    provider: &CryptoProvider,
    hosts: &[String],
) -> Fallible<LoadedCert> {
    let (cert_pem, key_pem) = generate_self_signed_pem(hosts, Duration::from_hours(24))?;
    parse_pem_pair(provider, cert_pem.as_bytes(), key_pem.expose())
}

#[cfg(feature = "acme")]
fn generate_self_signed_pem(
    hosts: &[String],
    lifetime: Duration,
) -> Fallible<(String, ZeroizingBytes)> {
    let key_pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|err| key_err(&format!("failed to generate ECDSA P-256 key: {err}")))?;
    let mut params = rcgen::CertificateParams::new(hosts.to_vec())
        .map_err(|err| cert_err(&format!("invalid self-signed SANs: {err}")))?;
    let now = SystemTime::now();
    params.not_before = now.checked_sub(NOT_BEFORE_SKEW).unwrap_or(now).into();
    params.not_after = now.checked_add(lifetime).unwrap_or(now).into();
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Timbre Music Server");
    let cert = params
        .self_signed(&key_pair)
        .map_err(|err| cert_err(&format!("failed to sign self-signed certificate: {err}")))?;
    let cert_pem = cert.pem();
    let key_pem = ZeroizingBytes::new(key_pair.serialize_pem().into_bytes());
    Ok((cert_pem, key_pem))
}

/// Ensure parent directory exists (Unix `0o700`) and write `contents`
/// atomically with Unix mode `0o600`.
#[cfg(feature = "acme")]
pub(crate) fn write_secret_file(path: &Path, contents: &[u8]) -> Fallible {
    io::write_atomic(path, contents, true)
}

/// Ensure parent directory exists (Unix `0o700`) and write public PEM bytes
/// atomically (Unix mode `0o644`).
#[cfg(feature = "acme")]
pub(crate) fn write_public_file(path: &Path, contents: &[u8]) -> Fallible {
    io::write_atomic(path, contents, false)
}

pub(crate) fn cert_err(reason: &str) -> Box<dyn timbre_kernel::Failure> {
    TlsFailure::CertInvalid {
        reason: reason.to_owned(),
    }
    .boxed()
}

pub(crate) fn key_err(reason: &str) -> Box<dyn timbre_kernel::Failure> {
    TlsFailure::KeyInvalid {
        reason: reason.to_owned(),
    }
    .boxed()
}

pub(crate) fn io_err(path: &Path, err: &std::io::Error) -> Box<dyn timbre_kernel::Failure> {
    TlsFailure::IoFailed {
        reason: format!("{}: {err}", path.display()),
    }
    .boxed()
}
