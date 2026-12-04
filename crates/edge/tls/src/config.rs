//! Configuration for built-in HTTPS under the `[tls]` section.

mod validate;

#[cfg(feature = "acme")]
pub(crate) use validate::https_directory_authority;
pub(crate) use validate::is_valid_dns_name;

use serde::Deserialize;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;
use timbre_edge_config::Config;
use timbre_kernel::Fallible;
use validate::{invalid, is_valid_contact, is_valid_public_dns_name, resolve_directory};

/// Let's Encrypt production ACME v2 directory URL.
pub const LETS_ENCRYPT_PRODUCTION: &str = "https://acme-v02.api.letsencrypt.org/directory";
/// Let's Encrypt staging ACME v2 directory URL.
pub const LETS_ENCRYPT_STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";
/// Default HSTS header value (1 year).
pub const DEFAULT_HSTS_VALUE: &str = "max-age=31536000";

/// How Timbre obtains its TLS certificate chain and private key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    /// Load operator-supplied PEM files and watch for hot-reload updates.
    #[default]
    Manual,
    /// Obtain and renew certificates automatically via ACME (RFC 8555).
    Acme,
    /// Generate and persist a local ECDSA P-256 self-signed certificate.
    SelfSigned,
}

/// Which `rustls` cryptographic provider to use (ADR 0002).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub enum TlsProviderChoice {
    /// Pick `graviola` when CPU features allow it, else fall back to `aws-lc-rs`.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// Require `rustls-graviola` (fails startup on CPUs lacking AVX2/CE).
    #[serde(rename = "graviola")]
    Graviola,
    /// Always use `aws-lc-rs`.
    #[serde(rename = "aws-lc-rs")]
    AwsLcRs,
}

/// Hybrid post-quantum key-exchange policy (`X25519MLKEM768`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PqKxPolicy {
    /// Order `X25519MLKEM768` first; allow classical fallback and log non-PQ handshakes.
    #[default]
    Prefer,
    /// Accept only hybrid post-quantum key exchange (`X25519MLKEM768`, TLS 1.3 only).
    Require,
}

/// Minimum accepted TLS protocol version.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub enum TlsMinVersion {
    /// TLS 1.3 only (default).
    #[default]
    #[serde(rename = "1.3")]
    Tls13,
    /// Allow TLS 1.2 alongside TLS 1.3 (forbidden when `pq_kx = "require"`).
    #[serde(rename = "1.2")]
    Tls12,
}

/// ACME domain validation challenge type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub enum AcmeChallenge {
    /// RFC 8737 `tls-alpn-01` on the main HTTPS port (default; no port 80 needed).
    #[default]
    #[serde(rename = "tls-alpn-01")]
    TlsAlpn01,
    /// RFC 8555 `http-01` served by a dedicated hardened HTTP challenge listener.
    #[serde(rename = "http-01")]
    Http01,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawTlsSection {
    enabled: bool,
    mode: TlsMode,
    provider: TlsProviderChoice,
    pq_kx: PqKxPolicy,
    min_version: TlsMinVersion,
    cert_file: Option<String>,
    key_file: Option<String>,
    reload_interval_secs: u64,
    hsts: Option<bool>,
    self_signed_hosts: Vec<String>,
    domains: Vec<String>,
    contact: Option<String>,
    directory: String,
    challenge: AcmeChallenge,
    http_challenge_listen: String,
    http_redirect: bool,
    state_dir: Option<String>,
    renew_before_days: u64,
}

impl Default for RawTlsSection {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: TlsMode::Manual,
            provider: TlsProviderChoice::Auto,
            pq_kx: PqKxPolicy::Prefer,
            min_version: TlsMinVersion::Tls13,
            cert_file: None,
            key_file: None,
            reload_interval_secs: 60,
            hsts: None,
            self_signed_hosts: vec!["localhost".to_owned(), "127.0.0.1".to_owned()],
            domains: Vec::new(),
            contact: None,
            directory: "letsencrypt".to_owned(),
            challenge: AcmeChallenge::TlsAlpn01,
            http_challenge_listen: "0.0.0.0:80".to_owned(),
            http_redirect: true,
            state_dir: None,
            renew_before_days: 30,
        }
    }
}

/// Validated `[tls]` configuration ready for startup.
#[derive(Clone, Debug)]
pub struct TlsConfig {
    /// Whether built-in HTTPS termination is enabled.
    pub enabled: bool,
    /// Certificate source mode (`manual`, `acme`, `self_signed`).
    pub mode: TlsMode,
    /// Crypto provider selection (`auto`, `graviola`, `aws-lc-rs`).
    pub provider: TlsProviderChoice,
    /// Post-quantum key exchange policy (`prefer` or `require`).
    pub pq_kx: PqKxPolicy,
    /// Minimum TLS protocol version (`1.3` or `1.2`).
    pub min_version: TlsMinVersion,
    /// PEM certificate chain file for `mode = "manual"`.
    pub cert_file: Option<PathBuf>,
    /// PEM private key file for `mode = "manual"`.
    pub key_file: Option<PathBuf>,
    /// Polling interval for manual PEM hot-reload (`Duration::ZERO` disables).
    pub reload_interval: Duration,
    /// Whether to emit `Strict-Transport-Security` on HTTPS responses.
    pub hsts: bool,
    /// Subject Alternative Names for `mode = "self_signed"`.
    pub self_signed_hosts: Vec<String>,
    /// Validated lowercase DNS domain names for `mode = "acme"`.
    pub domains: Vec<String>,
    /// Optional contact email (`mailto:...`) for ACME account registration.
    pub contact: Option<String>,
    /// Resolved HTTPS ACME directory URL.
    pub directory_url: String,
    /// ACME validation challenge (`tls-alpn-01` or `http-01`).
    pub challenge: AcmeChallenge,
    /// Bind address for the HTTP-01 challenge listener when `challenge = "http-01"`.
    pub http_challenge_listen: String,
    /// Whether the HTTP-01 listener redirects non-challenge traffic to HTTPS.
    pub http_redirect: bool,
    /// Directory where ACME state or self-signed certificates are stored.
    pub state_dir: PathBuf,
    /// Renew certificates when remaining lifetime is at or below this duration.
    pub renew_before: Duration,
}

impl Default for TlsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: TlsMode::Manual,
            provider: TlsProviderChoice::Auto,
            pq_kx: PqKxPolicy::Prefer,
            min_version: TlsMinVersion::Tls13,
            cert_file: None,
            key_file: None,
            reload_interval: Duration::from_secs(60),
            hsts: false,
            self_signed_hosts: vec!["localhost".to_owned(), "127.0.0.1".to_owned()],
            domains: Vec::new(),
            contact: None,
            directory_url: LETS_ENCRYPT_PRODUCTION.to_owned(),
            challenge: AcmeChallenge::TlsAlpn01,
            http_challenge_listen: "0.0.0.0:80".to_owned(),
            http_redirect: true,
            state_dir: PathBuf::from("data").join("tls"),
            renew_before: Duration::from_hours(720),
        }
    }
}

impl TlsConfig {
    /// Load and validate `[tls]` from `config`, resolving relative default
    /// `state_dir` under `data_dir`.
    ///
    /// # Errors
    /// Returns `config.invalid` on TOML/type errors or `tls.invalid_config` on
    /// contradictory or unsafe settings.
    pub fn from_config(config: &Config, data_dir: &str) -> Fallible<Self> {
        let raw: RawTlsSection = config.section("tls")?;
        Self::from_raw(raw, data_dir)
    }

    fn from_raw(raw: RawTlsSection, data_dir: &str) -> Fallible<Self> {
        let state_dir = match raw.state_dir.as_deref().map(str::trim) {
            Some("") => return Err(invalid("`state_dir` must not be empty")),
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(data_dir).join("tls"),
        };
        let directory_url = resolve_directory(&raw.directory)?;
        let hsts = raw.hsts.unwrap_or(raw.mode == TlsMode::Acme);
        if raw.renew_before_days == 0 || raw.renew_before_days > 365 {
            return Err(invalid("`renew_before_days` must be between 1 and 365"));
        }
        if raw.reload_interval_secs > 86_400 {
            return Err(invalid("`reload_interval_secs` must be at most 86400"));
        }

        let cfg = Self {
            enabled: raw.enabled,
            mode: raw.mode,
            provider: raw.provider,
            pq_kx: raw.pq_kx,
            min_version: raw.min_version,
            cert_file: non_empty_path(raw.cert_file),
            key_file: non_empty_path(raw.key_file),
            reload_interval: Duration::from_secs(raw.reload_interval_secs),
            hsts,
            self_signed_hosts: raw.self_signed_hosts,
            domains: raw.domains,
            contact: raw
                .contact
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty()),
            directory_url,
            challenge: raw.challenge,
            http_challenge_listen: raw.http_challenge_listen,
            http_redirect: raw.http_redirect,
            state_dir,
            renew_before: Duration::from_secs(raw.renew_before_days.saturating_mul(86_400)),
        };
        cfg.validate()
    }

    pub(crate) fn validate(mut self) -> Fallible<Self> {
        if self.pq_kx == PqKxPolicy::Require && self.min_version == TlsMinVersion::Tls12 {
            return Err(invalid(
                "`pq_kx = \"require\"` requires `min_version = \"1.3\"`",
            ));
        }
        if !self.enabled {
            return Ok(self);
        }
        match self.mode {
            TlsMode::Manual => {
                if self.cert_file.is_none() || self.key_file.is_none() {
                    return Err(invalid(
                        "`mode = \"manual\"` requires both `cert_file` and `key_file`",
                    ));
                }
            }
            TlsMode::SelfSigned => {
                if self.self_signed_hosts.is_empty() || self.self_signed_hosts.len() > 32 {
                    return Err(invalid(
                        "`self_signed_hosts` must list between 1 and 32 hosts",
                    ));
                }
                let mut clean = Vec::with_capacity(self.self_signed_hosts.len());
                for host in &self.self_signed_hosts {
                    let trimmed = host.trim();
                    if trimmed.parse::<IpAddr>().is_ok() {
                        clean.push(trimmed.to_owned());
                    } else if is_valid_dns_name(trimmed) {
                        clean.push(trimmed.to_ascii_lowercase());
                    } else {
                        return Err(invalid(
                            "`self_signed_hosts` contains an invalid host or IP",
                        ));
                    }
                }
                self.self_signed_hosts = clean;
            }
            TlsMode::Acme => {
                if self.domains.is_empty() || self.domains.len() > 16 {
                    return Err(invalid("`domains` must list between 1 and 16 DNS names"));
                }
                let mut clean = Vec::with_capacity(self.domains.len());
                for domain in &self.domains {
                    let trimmed = domain.trim();
                    if !is_valid_public_dns_name(trimmed) {
                        return Err(invalid(
                            "`domains` entries must be valid non-wildcard DNS hostnames",
                        ));
                    }
                    let lower = trimmed.to_ascii_lowercase();
                    if !clean.contains(&lower) {
                        clean.push(lower);
                    }
                }
                self.domains = clean;
                if validate::https_directory_authority(&self.directory_url).is_none() {
                    return Err(invalid(
                        "`directory_url` must be a clean `https://` URL without credentials or query",
                    ));
                }
                if let Some(contact) = &self.contact
                    && !is_valid_contact(contact)
                {
                    return Err(invalid("`contact` must be a valid email address"));
                }
                if self.challenge == AcmeChallenge::Http01
                    && self.http_challenge_listen.parse::<SocketAddr>().is_err()
                {
                    return Err(invalid(
                        "`http_challenge_listen` must be a valid socket address",
                    ));
                }
            }
        }
        Ok(self)
    }

    /// Return the `Strict-Transport-Security` header value when HSTS is enabled.
    #[must_use]
    pub const fn hsts_header(&self) -> Option<&'static str> {
        if self.hsts {
            Some(DEFAULT_HSTS_VALUE)
        } else {
            None
        }
    }
}

fn non_empty_path(raw: Option<String>) -> Option<PathBuf> {
    raw.map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}
