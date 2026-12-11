//! Strict DNS-pinned SSRF guard, host allowlist and fetch policy enforcement.

mod ip;

pub use ip::{is_forbidden_ip, is_forbidden_ipv4, is_forbidden_ipv6, is_ip_allowed};

use crate::failures::FetchFailure;
use crate::log_events::FETCH_BLOCKED;
use crate::transport::ProxyConfig;
use crate::url::{ParsedHost, ParsedUrl, Scheme};
use std::net::SocketAddr;
use std::time::Duration;
use timbre_kernel::{Ctx, Fallible, Secret, log};
use tokio::net::lookup_host;
use tokio::time::{Instant, timeout_at};

/// Hard ceiling and default maximum redirect hops followed per fetch.
pub const DEFAULT_MAX_REDIRECTS: usize = 5;

/// Default maximum buffered response body size (16 MiB).
pub const DEFAULT_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Default connect/header and buffered request timeout (30 seconds).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Default per-chunk idle timeout for streaming audio responses (30 seconds).
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Security and resource policy governing outbound HTTP/HTTPS fetches.
#[derive(Clone, Debug)]
pub struct FetchPolicy {
    /// Allow plain `http://` URLs in addition to `https://` (default: `false`).
    ///
    /// Forbidden when `proxy_url` is set outside loopback tests because HTTPS
    /// SNI and certificate verification protect proxied remote-DNS fetches.
    pub allow_http: bool,
    /// Fail-closed host allowlist: exact host (`cdn.example.com`) or leading
    /// wildcard suffix (`*.example.com`, matching subdomains only). Matched
    /// case-insensitively with trailing dots stripped. An empty allowlist
    /// denies all outbound fetches unless `any_public_host` is set.
    pub fetch_hosts: Vec<String>,
    /// Skip the `fetch_hosts` allowlist on direct (unproxied) fetches and
    /// accept any host, while still refusing every non-global address, port
    /// and scheme the rest of the policy forbids (default: `false`). Meant for
    /// admin-curated URLs such as internet radio stations, whose upstreams and
    /// redirect targets cannot be listed ahead of time.
    pub any_public_host: bool,
    /// Optional admin-configured outbound proxy (`http://` CONNECT or
    /// `socks5h://` remote DNS), stored inside [`Secret`] so proxy credentials
    /// never leak into logs or `Debug` output.
    pub proxy_url: Option<Secret<String>>,
    /// Maximum redirect hops followed per request (default: `5`, capped at `5`).
    pub max_redirects: usize,
    /// Maximum response body bytes permitted for buffered
    /// [`Fetcher::fetch_bytes`](crate::Fetcher::fetch_bytes) calls such as
    /// metadata, manifests, and artwork (default: 16 MiB).
    pub max_bytes: u64,
    /// Optional byte ceiling for streaming
    /// [`Fetcher::fetch`](crate::Fetcher::fetch) bodies (`None` by default so
    /// long audio tracks and live streams are never truncated).
    pub max_stream_bytes: Option<u64>,
    /// Connect, DNS, TLS, and response-header timeout per hop, and total wall
    /// deadline for buffered
    /// [`Fetcher::fetch_bytes`](crate::Fetcher::fetch_bytes) calls (default: 30 s).
    pub timeout: Duration,
    /// Maximum silence allowed between consecutive chunks when streaming via
    /// [`Fetcher::fetch`](crate::Fetcher::fetch) (default: 30 s).
    pub idle_timeout: Duration,
    /// Additional explicitly allowed destination ports beyond `443` (and `80`
    /// when `allow_http` is `true`). Empty by default.
    pub allowed_ports: Vec<u16>,
    /// Test-only escape hatch permitting loopback IP addresses (`127.0.0.0/8`,
    /// `::1`). Always `false` by default; never enable in production.
    pub allow_loopback_for_tests: bool,
}

impl Default for FetchPolicy {
    fn default() -> Self {
        Self {
            allow_http: false,
            fetch_hosts: Vec::new(),
            any_public_host: false,
            proxy_url: None,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            max_bytes: DEFAULT_MAX_BYTES,
            max_stream_bytes: None,
            timeout: DEFAULT_TIMEOUT,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            allowed_ports: Vec::new(),
            allow_loopback_for_tests: false,
        }
    }
}

/// Returns `true` when `pattern` is a safe host allowlist pattern for a plugin.
///
/// Permits exact hostnames (`cdn.example.com`) and subdomain wildcards scoped
/// to at least a two-label registrable suffix (`*.example.com`), rejecting
/// overly broad patterns such as `*`, `*.`, or `*.com`.
pub fn is_valid_host_pattern(pattern: &str) -> bool {
    let normalized = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() || normalized == "*" || normalized == "*." {
        return false;
    }
    let body = if let Some(suffix) = normalized.strip_prefix("*.") {
        if suffix.is_empty() || suffix.contains('*') {
            return false;
        }
        // Require at least two DNS labels after `*.` (reject `*.com`, `*.net`).
        if !suffix.contains('.') {
            return false;
        }
        suffix
    } else {
        if normalized.contains('*') {
            return false;
        }
        normalized.as_str()
    };
    body.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

/// Check whether `host` matches the fail-closed `fetch_hosts` allowlist.
///
/// An empty allowlist denies every host. A non-empty allowlist matches either
/// an exact hostname or a leading `*.domain.tld` subdomain suffix,
/// case-insensitively with trailing dots stripped.
pub fn host_allowed(host: &str, allowlist: &[String]) -> bool {
    if allowlist.is_empty() {
        return false;
    }
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    for entry in allowlist {
        let pattern = entry.trim().trim_end_matches('.').to_ascii_lowercase();
        if pattern.is_empty() || pattern == "*" || pattern == "*." {
            continue;
        }
        if let Some(suffix) = pattern.strip_prefix("*.") {
            if suffix.is_empty() || suffix.contains('*') || !suffix.contains('.') {
                continue;
            }
            if let Some(prefix) = normalized.strip_suffix(suffix)
                && prefix.ends_with('.')
                && prefix.len() > 1
            {
                return true;
            }
        } else if normalized == pattern {
            return true;
        }
    }
    false
}

/// Validate a complete DNS resolution result against `policy`.
///
/// Rejects if `addrs` is empty or if ANY returned IP address is forbidden,
/// returning all verified `SocketAddr` candidates in DNS order for pinned TCP
/// connect fallback (for example IPv6 to IPv4).
///
/// # Errors
/// Returns `fetch.dns_failed` when `addrs` is empty, or `fetch.address_forbidden`
/// when any address falls in a blocked range.
pub fn validate_resolved_addrs(
    host: &str,
    addrs: &[SocketAddr],
    policy: &FetchPolicy,
) -> Fallible<Vec<SocketAddr>> {
    if addrs.is_empty() {
        return Err(FetchFailure::DnsFailed {
            host: host.to_owned(),
            reason: "DNS lookup returned zero addresses".to_owned(),
        }
        .boxed());
    }
    for addr in addrs {
        if !is_ip_allowed(addr.ip(), policy.allow_loopback_for_tests) {
            return Err(FetchFailure::AddressForbidden {
                host: host.to_owned(),
                ip: addr.ip(),
            }
            .boxed());
        }
    }
    Ok(addrs.to_vec())
}

/// Validate scheme, port, literal IP, and host allowlist (shared by direct and
/// proxied transports).
fn validate_url_policy(ctx: &Ctx, url: &ParsedUrl, policy: &FetchPolicy) -> Fallible {
    let host_label = url.host_str();

    if url.scheme == Scheme::Http && !policy.allow_http {
        log!(
            ctx,
            warn,
            FETCH_BLOCKED,
            host = host_label.as_str(),
            reason = "scheme_forbidden",
        );
        return Err(FetchFailure::SchemeForbidden {
            scheme: url.scheme.as_str().to_owned(),
        }
        .boxed());
    }

    if !port_allowed(url.scheme, url.port, policy) {
        log!(
            ctx,
            warn,
            FETCH_BLOCKED,
            host = host_label.as_str(),
            reason = "port_forbidden",
        );
        return Err(FetchFailure::PortForbidden { port: url.port }.boxed());
    }

    // Reject forbidden IP literals immediately before allowlist checks so SSRF
    // attempts against private/metadata IPs always report `address_forbidden`.
    if let ParsedHost::Ip(ip) = &url.host
        && !is_ip_allowed(*ip, policy.allow_loopback_for_tests)
    {
        log!(
            ctx,
            warn,
            FETCH_BLOCKED,
            host = host_label.as_str(),
            reason = "address_forbidden",
        );
        return Err(FetchFailure::AddressForbidden {
            host: host_label,
            ip: *ip,
        }
        .boxed());
    }

    let open_to_any = policy.any_public_host && policy.proxy_url.is_none();
    if !open_to_any && !host_allowed(&host_label, &policy.fetch_hosts) {
        log!(
            ctx,
            warn,
            FETCH_BLOCKED,
            host = host_label.as_str(),
            reason = "host_forbidden",
        );
        return Err(FetchFailure::HostForbidden { host: host_label }.boxed());
    }

    Ok(())
}

/// Validate a destination URL before tunneling through an admin proxy.
///
/// DNS resolution is intentionally deferred to the exit proxy (`http://`
/// CONNECT or `socks5h://` remote DNS) so geo-routed providers do not leak
/// local DNS. Security relies on HTTPS + SNI + `WebPKI` certificate validation
/// combined with the fail-closed `fetch_hosts` allowlist and rejection of
/// non-public IP literals and self-targeting proxy endpoints.
pub(crate) fn validate_for_proxy(
    ctx: &Ctx,
    url: &ParsedUrl,
    policy: &FetchPolicy,
    proxy: &ProxyConfig,
) -> Fallible {
    let host_label = url.host_str();
    if url.scheme == Scheme::Http && !policy.allow_loopback_for_tests {
        log!(
            ctx,
            warn,
            FETCH_BLOCKED,
            host = host_label.as_str(),
            reason = "proxy_plain_http_forbidden",
        );
        return Err(FetchFailure::SchemeForbidden {
            scheme: url.scheme.as_str().to_owned(),
        }
        .boxed());
    }
    if proxy.matches_destination(url) {
        log!(
            ctx,
            warn,
            FETCH_BLOCKED,
            host = host_label.as_str(),
            reason = "proxy_self_target_forbidden",
        );
        return Err(FetchFailure::HostForbidden { host: host_label }.boxed());
    }
    validate_url_policy(ctx, url, policy)
}

/// Validate scheme, port, host allowlist and DNS resolution, returning all
/// verified `SocketAddr`s pinned for direct TCP connect fallback.
pub(crate) async fn validate_and_pin(
    ctx: &Ctx,
    url: &ParsedUrl,
    policy: &FetchPolicy,
    deadline: Instant,
) -> Fallible<Vec<SocketAddr>> {
    validate_url_policy(ctx, url, policy)?;
    let host_label = url.host_str();

    match &url.host {
        ParsedHost::Ip(ip) => Ok(vec![SocketAddr::new(*ip, url.port)]),
        ParsedHost::Domain(domain) => {
            let resolved = timeout_at(deadline, lookup_host((domain.as_str(), url.port)))
                .await
                .map_err(|_| {
                    FetchFailure::Timeout {
                        host: host_label.clone(),
                    }
                    .boxed()
                })?
                .map_err(|err| {
                    FetchFailure::DnsFailed {
                        host: host_label.clone(),
                        reason: err.to_string(),
                    }
                    .boxed()
                })?;

            let addrs: Vec<SocketAddr> = resolved.collect();
            let pinned =
                validate_resolved_addrs(&host_label, &addrs, policy).inspect_err(|_| {
                    log!(
                        ctx,
                        warn,
                        FETCH_BLOCKED,
                        host = host_label.as_str(),
                        reason = "resolved_address_forbidden",
                    );
                })?;
            Ok(pinned)
        }
    }
}

fn port_allowed(scheme: Scheme, port: u16, policy: &FetchPolicy) -> bool {
    let default_ok = match scheme {
        Scheme::Https => port == 443,
        Scheme::Http => policy.allow_http && port == 80,
    };
    default_ok || policy.allowed_ports.contains(&port)
}
