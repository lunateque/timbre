//! Strict HTTP/HTTPS URL parser and RFC 3986 relative reference resolver.
//!
//! Rejects control bytes, whitespace, backslashes, userinfo (`@`), and
//! non-canonical numeric hostnames (`2130706433`, `0177.0.0.1`, `127.1`) so
//! URL validation and wire serialization cannot disagree across SSRF checks.

mod resolve;

use crate::failures::FetchFailure;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use timbre_kernel::Fallible;

/// Supported URL schemes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Scheme {
    Http,
    Https,
}

impl Scheme {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    pub(crate) const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

/// Validated URL host: either a canonical lowercase DNS name or a literal IP.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ParsedHost {
    Domain(String),
    Ip(IpAddr),
}

impl ParsedHost {
    pub(crate) fn as_display_str(&self) -> String {
        match self {
            Self::Domain(name) => name.clone(),
            Self::Ip(ip) => ip.to_string(),
        }
    }

    pub(crate) fn authority_host(&self) -> String {
        match self {
            Self::Domain(name) => name.clone(),
            Self::Ip(IpAddr::V4(v4)) => v4.to_string(),
            Self::Ip(IpAddr::V6(v6)) => format!("[{v6}]"),
        }
    }
}

/// Tuple identifying an HTTP origin `(scheme, host, port)` for redirect header
/// stripping.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Origin {
    pub(crate) scheme: Scheme,
    pub(crate) host: ParsedHost,
    pub(crate) port: u16,
}

/// Validated absolute `http://` or `https://` URL.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ParsedUrl {
    pub(crate) scheme: Scheme,
    pub(crate) host: ParsedHost,
    pub(crate) port: u16,
    pub(crate) path: String,
    pub(crate) query: Option<String>,
}

impl fmt::Debug for ParsedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted_url())
    }
}

impl ParsedUrl {
    /// Parse an absolute `http://` or `https://` URL.
    pub(crate) fn parse(raw: &str) -> Fallible<Self> {
        validate_url_chars(raw)?;
        let Some((scheme_raw, after_scheme)) = raw.split_once("://") else {
            if let Some((scheme_only, _)) = split_scheme_prefix(raw) {
                return Err(FetchFailure::SchemeForbidden {
                    scheme: scheme_only.to_ascii_lowercase(),
                }
                .boxed());
            }
            return Err(invalid_url("URL must include an explicit scheme and `://`"));
        };

        let scheme = parse_scheme(scheme_raw)?;
        let (authority, rest) = split_authority_and_rest(after_scheme);
        if authority.is_empty() {
            return Err(invalid_url("URL authority is empty"));
        }
        if authority.contains('@') {
            return Err(invalid_url("URL userinfo (`@`) is not permitted"));
        }

        let (host, explicit_port) = parse_authority(authority)?;
        let port = explicit_port.unwrap_or_else(|| scheme.default_port());
        let (path, query) = parse_path_and_query(rest)?;
        let parsed = Self {
            scheme,
            host,
            port,
            path,
            query,
        };
        validate_request_target(&parsed.request_target())?;
        Ok(parsed)
    }

    /// Tuple identifying the HTTP origin `(scheme, host, port)`.
    pub(crate) fn origin(&self) -> Origin {
        Origin {
            scheme: self.scheme,
            host: self.host.clone(),
            port: self.port,
        }
    }

    /// Normalized hostname or IP string (no brackets around IPv6).
    pub(crate) fn host_str(&self) -> String {
        self.host.as_display_str()
    }

    /// HTTP `Host` header value (brackets IPv6 and includes non-default ports).
    pub(crate) fn host_header(&self) -> String {
        let host = self.host.authority_host();
        if self.port == self.scheme.default_port() {
            host
        } else {
            format!("{host}:{}", self.port)
        }
    }

    /// Wire request-target (`path` plus optional `?query`, never fragment).
    pub(crate) fn request_target(&self) -> String {
        match &self.query {
            Some(q) => format!("{}?{q}", self.path),
            None => self.path.clone(),
        }
    }

    /// Path component only (never includes query string or fragment).
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// ASCII file extension from the path segment, ignoring query strings.
    pub(crate) fn path_extension(&self) -> Option<&str> {
        let last_segment = self.path.rsplit('/').next()?;
        let (_, ext) = last_segment.rsplit_once('.')?;
        if ext.is_empty() || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        Some(ext)
    }

    /// Full canonical URL string including any query string.
    pub(crate) fn to_url_string(&self) -> String {
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            self.request_target()
        )
    }

    /// Log-safe URL string omitting any query parameters.
    pub(crate) fn redacted_url(&self) -> String {
        format!(
            "{}://{}{}",
            self.scheme.as_str(),
            self.host_header(),
            self.path
        )
    }
}

pub(super) fn invalid_url(reason: impl Into<String>) -> Box<dyn timbre_kernel::Failure> {
    FetchFailure::InvalidUrl {
        reason: reason.into(),
    }
    .boxed()
}

pub(super) fn validate_url_chars(input: &str) -> Fallible {
    if input.is_empty() {
        return Err(invalid_url("URL is empty"));
    }
    for byte in input.bytes() {
        if byte <= 0x20 || byte >= 0x7F || byte == b'\\' {
            return Err(invalid_url(
                "URL contains forbidden control, space, backslash or non-ASCII byte",
            ));
        }
    }
    Ok(())
}

pub(super) fn split_scheme_prefix(input: &str) -> Option<(&str, &str)> {
    let colon = input.find(':')?;
    let (prefix, rest) = input.split_at(colon);
    if prefix.is_empty() {
        return None;
    }
    let mut bytes = prefix.bytes();
    if !bytes.next().is_some_and(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    if !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
        return None;
    }
    Some((prefix, rest))
}

pub(super) fn strip_fragment(input: &str) -> &str {
    match input.split_once('#') {
        Some((before, _)) => before,
        None => input,
    }
}

pub(super) fn validate_request_target(target: &str) -> Fallible {
    http::Uri::try_from(target)
        .map(|_| ())
        .map_err(|_| invalid_url("URL path or query is not a valid HTTP request-target"))
}

fn parse_scheme(scheme_raw: &str) -> Fallible<Scheme> {
    if scheme_raw.eq_ignore_ascii_case("https") {
        Ok(Scheme::Https)
    } else if scheme_raw.eq_ignore_ascii_case("http") {
        Ok(Scheme::Http)
    } else if scheme_raw.is_empty()
        || !scheme_raw
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic())
        || !scheme_raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        Err(invalid_url("URL scheme syntax is invalid"))
    } else {
        Err(FetchFailure::SchemeForbidden {
            scheme: scheme_raw.to_ascii_lowercase(),
        }
        .boxed())
    }
}

fn split_authority_and_rest(after_scheme: &str) -> (&str, &str) {
    match after_scheme.find(['/', '?', '#']) {
        Some(pos) => after_scheme.split_at(pos),
        None => (after_scheme, ""),
    }
}

fn parse_authority(authority: &str) -> Fallible<(ParsedHost, Option<u16>)> {
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6_str, after_close)) = after_open.split_once(']') else {
            return Err(invalid_url("unclosed IPv6 literal in URL authority"));
        };
        let ipv6: Ipv6Addr = ipv6_str
            .parse()
            .map_err(|_| invalid_url("invalid IPv6 literal in URL authority"))?;
        let port = parse_optional_port(after_close)?;
        return Ok((ParsedHost::Ip(IpAddr::V6(ipv6)), port));
    }

    let (host_raw, port_tail) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    let port = match port_tail {
        Some(p) => Some(parse_port_digits(p)?),
        None => None,
    };

    if let Ok(ipv4) = host_raw.parse::<Ipv4Addr>() {
        return Ok((ParsedHost::Ip(IpAddr::V4(ipv4)), port));
    }

    let domain = validate_domain(host_raw)?;
    Ok((ParsedHost::Domain(domain), port))
}

fn parse_optional_port(tail: &str) -> Fallible<Option<u16>> {
    if tail.is_empty() {
        return Ok(None);
    }
    let Some(digits) = tail.strip_prefix(':') else {
        return Err(invalid_url("unexpected characters after IPv6 authority"));
    };
    parse_port_digits(digits).map(Some)
}

fn parse_port_digits(digits: &str) -> Fallible<u16> {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_url("URL port must contain ASCII digits only"));
    }
    let port: u16 = digits
        .parse()
        .map_err(|_| invalid_url("URL port is out of range"))?;
    if port == 0 {
        return Err(invalid_url("URL port 0 is not valid"));
    }
    Ok(port)
}

fn validate_domain(raw: &str) -> Fallible<String> {
    let stripped = raw.strip_suffix('.').unwrap_or(raw);
    if stripped.is_empty() || stripped.len() > 253 {
        return Err(invalid_url("URL hostname length is invalid"));
    }
    let lower = stripped.to_ascii_lowercase();
    let mut last_label = "";
    for label in lower.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(invalid_url("URL hostname contains an invalid DNS label"));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(invalid_url(
                "URL hostname label cannot start or end with `-`",
            ));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(invalid_url("URL hostname contains an invalid character"));
        }
        last_label = label;
    }
    // Reject non-canonical numeric/hex IPv4 shorthands (e.g. `2130706433`,
    // `0177.0.0.1`, `127.1`, `0x7f000001`): a valid DNS TLD is never numeric.
    let all_digits = last_label.bytes().all(|b| b.is_ascii_digit());
    let hex_prefixed = last_label
        .strip_prefix("0x")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit()));
    if all_digits || hex_prefixed {
        return Err(invalid_url(
            "non-canonical numeric hostname is not permitted",
        ));
    }
    Ok(lower)
}

fn parse_path_and_query(rest: &str) -> Fallible<(String, Option<String>)> {
    let without_fragment = strip_fragment(rest);
    let (path_raw, query) = match without_fragment.split_once('?') {
        Some((p, q)) => (p, Some(q.to_owned())),
        None => (without_fragment, None),
    };
    let path = if path_raw.is_empty() {
        "/".to_owned()
    } else if path_raw.starts_with('/') {
        path_raw.to_owned()
    } else {
        return Err(invalid_url("URL path must begin with `/`"));
    };
    Ok((path, query))
}
