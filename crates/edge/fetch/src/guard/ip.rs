//! Non-public IPv4 and IPv6 SSRF address classification.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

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
