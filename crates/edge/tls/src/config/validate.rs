//! Pure string validators for `[tls]` hostnames, ACME contact emails, and
//! directory URLs.

use crate::config::{LETS_ENCRYPT_PRODUCTION, LETS_ENCRYPT_STAGING};
use crate::failures::TlsFailure;
use std::net::IpAddr;
use timbre_kernel::Fallible;

/// Extract and validate `(host_without_brackets, port_or_443)` from an
/// `https://` directory URL (forbidding userinfo `@`, queries `?`, fragments `#`).
pub(crate) fn https_directory_authority(url: &str) -> Option<(&str, u16)> {
    let rest = url.strip_prefix("https://")?;
    if url.len() > 512
        || url.contains('?')
        || url.contains('#')
        || url.bytes().any(|b| !b.is_ascii_graphic())
    {
        return None;
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let (ip, tail) = after_open.split_once(']')?;
        let port = if tail.is_empty() {
            443
        } else {
            tail.strip_prefix(':')?.parse::<u16>().ok()?
        };
        ip.parse::<IpAddr>().ok()?;
        (ip, port)
    } else if let Some((h, p)) = authority.split_once(':') {
        (h, p.parse::<u16>().ok()?)
    } else {
        (authority, 443)
    };
    if host.is_empty() || port == 0 {
        return None;
    }
    if host.parse::<IpAddr>().is_ok() || is_valid_dns_name(host) {
        Some((host, port))
    } else {
        None
    }
}

pub(super) fn resolve_directory(raw: &str) -> Fallible<String> {
    let trimmed = raw.trim();
    match trimmed {
        "" | "letsencrypt" => Ok(LETS_ENCRYPT_PRODUCTION.to_owned()),
        "letsencrypt-staging" => Ok(LETS_ENCRYPT_STAGING.to_owned()),
        other => {
            if https_directory_authority(other).is_none() {
                return Err(invalid(
                    "`directory` must be `letsencrypt`, `letsencrypt-staging`, or a clean `https://` URL without credentials or query",
                ));
            }
            Ok(other.to_owned())
        }
    }
}

/// Validate a DNS hostname (allowing single-label `localhost` for local certs).
pub(crate) fn is_valid_dns_name(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host.split('.').all(|label| {
            let b = label.as_bytes();
            !b.is_empty()
                && b.len() <= 63
                && b.first().is_some_and(u8::is_ascii_alphanumeric)
                && b.last().is_some_and(u8::is_ascii_alphanumeric)
                && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
        })
}

/// Validate a public ACME DNS hostname (at least two labels, no wildcards/IPs).
pub(crate) fn is_valid_public_dns_name(host: &str) -> bool {
    host.contains('.') && host.parse::<IpAddr>().is_err() && is_valid_dns_name(host)
}

pub(super) fn is_valid_contact(email: &str) -> bool {
    let stripped = email.strip_prefix("mailto:").unwrap_or(email);
    let Some((local, domain)) = stripped.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && !local
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        && is_valid_public_dns_name(domain)
}

pub(super) fn invalid(reason: &str) -> Box<dyn timbre_kernel::Failure> {
    TlsFailure::InvalidConfig {
        reason: reason.to_owned(),
    }
    .boxed()
}
