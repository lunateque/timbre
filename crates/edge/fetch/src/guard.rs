//! Strict DNS-pinned SSRF guard, host allowlist and fetch policy enforcement.

use crate::failures::FetchFailure;
use crate::log_events::FETCH_BLOCKED;
use crate::url::{ParsedHost, ParsedUrl, Scheme};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use timbre_kernel::{Ctx, Fallible, log};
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchPolicy {
    /// Allow plain `http://` URLs in addition to `https://` (default: `false`).
    pub allow_http: bool,
    /// Fail-closed host allowlist: exact host (`cdn.example.com`) or leading
    /// wildcard suffix (`*.example.com`, matching subdomains only). Matched
    /// case-insensitively with trailing dots stripped. An empty allowlist
    /// denies all outbound fetches.
    pub fetch_hosts: Vec<String>,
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

/// Returns `true` when `ip` falls inside any blocked non-public IPv4 or IPv6
/// range (RFC 1918, loopback, link-local, metadata, CGNAT, ULA, multicast,
/// reserved, IPv4-mapped `::ffff:0:0/96`, or NAT64 `64:ff9b::/96`).
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

/// Returns `true` when `v4` falls inside any blocked non-public IPv4 CIDR.
pub const fn is_forbidden_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    // 0.0.0.0/8 ("this network" / unspecified)
    if a == 0 {
        return true;
    }
    // 10.0.0.0/8 (RFC 1918)
    if a == 10 {
        return true;
    }
    // 100.64.0.0/10 (RFC 6598 CGNAT)
    if a == 100 && b >= 64 && b <= 127 {
        return true;
    }
    // 127.0.0.0/8 (loopback)
    if a == 127 {
        return true;
    }
    // 169.254.0.0/16 (link-local + cloud metadata 169.254.169.254)
    if a == 169 && b == 254 {
        return true;
    }
    // 172.16.0.0/12 (RFC 1918)
    if a == 172 && b >= 16 && b <= 31 {
        return true;
    }
    // 192.0.0.0/24 (IETF protocol assignments) & 192.0.2.0/24 (TEST-NET-1)
    if a == 192 && b == 0 && (c == 0 || c == 2) {
        return true;
    }
    // 192.168.0.0/16 (RFC 1918)
    if a == 192 && b == 168 {
        return true;
    }
    // 198.18.0.0/15 (benchmarking)
    if a == 198 && (b == 18 || b == 19) {
        return true;
    }
    // 198.51.100.0/24 (TEST-NET-2)
    if a == 198 && b == 51 && c == 100 {
        return true;
    }
    // 203.0.113.0/24 (TEST-NET-3)
    if a == 203 && b == 0 && c == 113 {
        return true;
    }
    // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved / broadcast)
    a >= 224
}

/// Returns `true` when `v6` falls inside any blocked non-public IPv6 prefix or
/// embeds a blocked IPv4 address via `::ffff:0:0/96`, `64:ff9b::/96` or `2002::/16`.
pub fn is_forbidden_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_forbidden_ipv4(mapped);
    }

    let [s0, s1, s2, s3, s4, s5, s6, s7] = v6.segments();

    // `::` (unspecified), `::1` (loopback), and deprecated IPv4-compatible `::/96`.
    if [s0, s1, s2, s3, s4, s5] == [0, 0, 0, 0, 0, 0] {
        return true;
    }
    // RFC 2765 IPv4-translated `::ffff:0:0:0/96`.
    if [s0, s1, s2, s3, s4, s5] == [0, 0, 0, 0, 0xffff, 0] {
        return true;
    }
    // RFC 6052 well-known NAT64 prefix `64:ff9b::/96`: inspect embedded IPv4.
    if [s0, s1, s2, s3, s4, s5] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        return is_forbidden_ipv4(embedded_ipv4(s6, s7));
    }
    // RFC 8215 local-use NAT64 `64:ff9b:1::/48`.
    if s0 == 0x0064 && s1 == 0xff9b && s2 == 0x0001 {
        return true;
    }
    // RFC 6666 discard-only `100::/64`.
    if [s0, s1, s2, s3] == [0x0100, 0, 0, 0] {
        return true;
    }
    // RFC 3849 documentation `2001:db8::/32`.
    if s0 == 0x2001 && s1 == 0x0db8 {
        return true;
    }
    // 6to4 `2002::/16`: inspect embedded IPv4 in segments 1..=2.
    if s0 == 0x2002 {
        return is_forbidden_ipv4(embedded_ipv4(s1, s2));
    }
    // `fc00::/7` (ULA)
    if (s0 & 0xfe00) == 0xfc00 {
        return true;
    }
    // `fe80::/10` (link-local) and `fec0::/10` (deprecated site-local)
    if (s0 & 0xffc0) == 0xfe80 || (s0 & 0xffc0) == 0xfec0 {
        return true;
    }
    // `ff00::/8` (multicast)
    (s0 & 0xff00) == 0xff00
}

const fn embedded_ipv4(hi: u16, lo: u16) -> Ipv4Addr {
    let [a, b] = hi.to_be_bytes();
    let [c, d] = lo.to_be_bytes();
    Ipv4Addr::new(a, b, c, d)
}

/// Returns `true` when `ip` is permitted under `allow_loopback_for_tests`.
pub fn is_ip_allowed(ip: IpAddr, allow_loopback_for_tests: bool) -> bool {
    if allow_loopback_for_tests && is_loopback_addr(ip) {
        return true;
    }
    !is_forbidden_ip(ip)
}

fn is_loopback_addr(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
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
            if suffix.is_empty() || suffix.contains('*') {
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

/// Validate scheme, port, host allowlist and DNS resolution, returning all
/// verified `SocketAddr`s pinned for direct TCP connect fallback.
pub(crate) async fn validate_and_pin(
    ctx: &Ctx,
    url: &ParsedUrl,
    policy: &FetchPolicy,
    deadline: Instant,
) -> Fallible<Vec<SocketAddr>> {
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

    if !host_allowed(&host_label, &policy.fetch_hosts) {
        log!(
            ctx,
            warn,
            FETCH_BLOCKED,
            host = host_label.as_str(),
            reason = "host_forbidden",
        );
        return Err(FetchFailure::HostForbidden { host: host_label }.boxed());
    }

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
