//! SSRF IP matrix, DNS pinning validation, host allowlist and URL evasion tests.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use timbre_edge_fetch::failures::{
    ADDRESS_FORBIDDEN, DNS_FAILED, HOST_FORBIDDEN, INVALID_URL, PORT_FORBIDDEN, SCHEME_FORBIDDEN,
};
use timbre_edge_fetch::{
    FetchPolicy, FetchRequest, Fetcher, host_allowed, is_forbidden_ip, is_ip_allowed,
    validate_resolved_addrs,
};
use timbre_kernel::testing::{Shared, fixed};
use timbre_kernel::{Ctx, Format, LogFilter, Logger, Registry, ThreadRuntime};

#[expect(clippy::expect_used, reason = "test context setup")]
fn test_ctx() -> Ctx {
    let sink = Shared::default();
    let filter = LogFilter::parse("debug").expect("valid filter");
    let logger = Logger::new(filter, Format::Json, Box::new(sink), fixed);
    let kernel = Registry::new().finish(logger, Arc::new(ThreadRuntime::new()));
    Ctx::root(&kernel)
}

#[test]
fn ssrf_ipv4_blocked_and_allowed_matrix() {
    let blocked = [
        // 0.0.0.0/8
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::new(0, 255, 255, 255),
        // 10.0.0.0/8 (RFC 1918)
        Ipv4Addr::new(10, 0, 0, 0),
        Ipv4Addr::new(10, 0, 0, 1),
        Ipv4Addr::new(10, 255, 255, 255),
        // 100.64.0.0/10 (CGNAT)
        Ipv4Addr::new(100, 64, 0, 0),
        Ipv4Addr::new(100, 64, 0, 1),
        Ipv4Addr::new(100, 127, 255, 255),
        // 127.0.0.0/8 (loopback)
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::new(127, 255, 255, 254),
        // 169.254.0.0/16 (link-local + cloud metadata)
        Ipv4Addr::new(169, 254, 0, 1),
        Ipv4Addr::new(169, 254, 169, 254),
        Ipv4Addr::new(169, 254, 255, 254),
        // 172.16.0.0/12 (RFC 1918)
        Ipv4Addr::new(172, 16, 0, 1),
        Ipv4Addr::new(172, 24, 10, 5),
        Ipv4Addr::new(172, 31, 255, 255),
        // 192.0.0.0/24 & 192.0.2.0/24
        Ipv4Addr::new(192, 0, 0, 1),
        Ipv4Addr::new(192, 0, 2, 1),
        // 192.168.0.0/16 (RFC 1918)
        Ipv4Addr::new(192, 168, 0, 1),
        Ipv4Addr::new(192, 168, 255, 254),
        // 198.18.0.0/15 (benchmarking) & documentation nets
        Ipv4Addr::new(198, 18, 0, 1),
        Ipv4Addr::new(198, 19, 255, 254),
        Ipv4Addr::new(198, 51, 100, 1),
        Ipv4Addr::new(203, 0, 113, 1),
        // 224.0.0.0/4 (multicast)
        Ipv4Addr::new(224, 0, 0, 1),
        Ipv4Addr::new(239, 255, 255, 255),
        // 240.0.0.0/4 (reserved / broadcast)
        Ipv4Addr::new(240, 0, 0, 1),
        Ipv4Addr::BROADCAST,
    ];

    for ip in blocked {
        assert!(
            is_forbidden_ip(IpAddr::V4(ip)),
            "expected IPv4 {ip} to be blocked"
        );
    }

    let allowed = [
        Ipv4Addr::new(1, 1, 1, 1),
        Ipv4Addr::new(8, 8, 8, 8),
        Ipv4Addr::new(9, 255, 255, 255),
        Ipv4Addr::new(11, 0, 0, 1),
        Ipv4Addr::new(93, 184, 216, 34),
        Ipv4Addr::new(100, 63, 255, 255),
        Ipv4Addr::new(100, 128, 0, 1),
        Ipv4Addr::new(169, 253, 255, 255),
        Ipv4Addr::new(169, 255, 0, 1),
        Ipv4Addr::new(172, 15, 255, 255),
        Ipv4Addr::new(172, 32, 0, 1),
        Ipv4Addr::new(192, 0, 1, 1),
        Ipv4Addr::new(192, 167, 255, 255),
        Ipv4Addr::new(192, 169, 0, 1),
        Ipv4Addr::new(198, 17, 255, 255),
        Ipv4Addr::new(198, 20, 0, 1),
        Ipv4Addr::new(223, 255, 255, 255),
    ];

    for ip in allowed {
        assert!(
            !is_forbidden_ip(IpAddr::V4(ip)),
            "expected public IPv4 {ip} to be allowed"
        );
    }
}

#[test]
fn ssrf_ipv6_blocked_and_allowed_matrix() {
    let blocked_strs = [
        // Unspecified & loopback & deprecated IPv4-compatible
        "::",
        "::1",
        "::127.0.0.1",
        "::169.254.169.254",
        // ULA fc00::/7
        "fc00::1",
        "fd00::1",
        "fdff:ffff:ffff::1",
        // Link-local fe80::/10 & deprecated site-local fec0::/10
        "fe80::1",
        "febf::1",
        "fec0::1",
        // Multicast ff00::/8
        "ff00::1",
        "ff02::1",
        "ffff::1",
        // IPv4-mapped ::ffff:0:0/96 wrapping blocked IPv4 ranges
        "::ffff:0.0.0.0",
        "::ffff:10.0.0.1",
        "::ffff:100.64.0.1",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "::ffff:172.16.0.1",
        "::ffff:192.168.1.1",
        "::ffff:224.0.0.1",
        "::ffff:255.255.255.255",
        // NAT64 64:ff9b::/96 wrapping blocked IPv4 ranges + local-use 64:ff9b:1::/48
        "64:ff9b::10.0.0.1",
        "64:ff9b::127.0.0.1",
        "64:ff9b::169.254.169.254",
        "64:ff9b::192.168.0.1",
        "64:ff9b:1::1.1.1.1",
        // 6to4 wrapping private/loopback IPv4, discard-only, documentation
        "2002:7f00:0001::1",
        "2002:a9fe:a9fe::1",
        "100::1",
        "2001:db8::1",
    ];

    for text in blocked_strs {
        let ip: Ipv6Addr = text.parse().expect("valid IPv6 literal");
        assert!(
            is_forbidden_ip(IpAddr::V6(ip)),
            "expected IPv6 {text} to be blocked"
        );
    }

    let allowed_strs = [
        "2606:4700:4700::1111",
        "2001:4860:4860::8888",
        "2a00:1450:4001:81f::200e",
        "::ffff:1.1.1.1",
        "::ffff:93.184.216.34",
        "64:ff9b::1.1.1.1",
        "64:ff9b::8.8.8.8",
    ];

    for text in allowed_strs {
        let ip: Ipv6Addr = text.parse().expect("valid IPv6 literal");
        assert!(
            !is_forbidden_ip(IpAddr::V6(ip)),
            "expected public IPv6 {text} to be allowed"
        );
    }
}

#[test]
fn allow_loopback_escape_hatch_only_permits_loopback() {
    let v4_loop = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let v6_loop = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let mapped_loop = IpAddr::V6("::ffff:127.0.0.1".parse().expect("mapped loopback"));
    let metadata = IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254));
    let rfc1918 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let ula = IpAddr::V6("fd00::1".parse().expect("ula"));

    assert!(!is_ip_allowed(v4_loop, false));
    assert!(!is_ip_allowed(v6_loop, false));
    assert!(!is_ip_allowed(mapped_loop, false));

    assert!(is_ip_allowed(v4_loop, true));
    assert!(is_ip_allowed(v6_loop, true));
    assert!(is_ip_allowed(mapped_loop, true));
    assert!(!is_ip_allowed(metadata, true));
    assert!(!is_ip_allowed(rfc1918, true));
    assert!(!is_ip_allowed(ula, true));
}

#[test]
fn validate_resolved_addrs_checks_every_record_and_pins_first() {
    let policy = FetchPolicy::default();

    let empty_err = validate_resolved_addrs("example.com", &[], &policy)
        .expect_err("empty DNS response must fail");
    assert_eq!(empty_err.code(), DNS_FAILED);

    let public_a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443);
    let public_b = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443);
    let private_c = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 443);

    // Even if the first record is public, ANY private record rejects the entire hop.
    let mixed_err = validate_resolved_addrs("dual.example.com", &[public_a, private_c], &policy)
        .expect_err("mixed public + private DNS response must fail");
    assert_eq!(mixed_err.code(), ADDRESS_FORBIDDEN);

    let pinned = validate_resolved_addrs("ok.example.com", &[public_a, public_b], &policy)
        .expect("all-public DNS response succeeds");
    assert_eq!(pinned, vec![public_a, public_b]);
}

#[test]
fn host_allowlist_matching_rules() {
    assert!(!host_allowed("anything.example.com", &[]));

    let list = vec![
        "api.example.com".to_owned(),
        "*.cdn.example.org.".to_owned(),
        "*".to_owned(),
        "*.".to_owned(),
    ];

    assert!(host_allowed("api.example.com", &list));
    assert!(host_allowed("API.EXAMPLE.COM.", &list));
    assert!(host_allowed("edge1.cdn.example.org", &list));
    assert!(host_allowed("a.b.cdn.example.org.", &list));

    assert!(!host_allowed("cdn.example.org", &list));
    assert!(!host_allowed("evilcdn.example.org", &list));
    assert!(!host_allowed("sub.api.example.com", &list));
    assert!(!host_allowed("other.net", &list));
}

#[tokio::test]
async fn url_parser_and_policy_block_ssrf_evasions_before_connect() {
    let ctx = test_ctx();
    let default_fetcher = Fetcher::new(FetchPolicy::default()).expect("build fetcher");

    let cases = [
        ("http://example.com/a", SCHEME_FORBIDDEN),
        ("file:///etc/passwd", SCHEME_FORBIDDEN),
        ("ftp://example.com/a", SCHEME_FORBIDDEN),
        ("gopher://127.0.0.1:70/", SCHEME_FORBIDDEN),
        ("https://example.com:8443/a", PORT_FORBIDDEN),
        ("https://example.com:80/a", PORT_FORBIDDEN),
        ("https://127.0.0.1/a", ADDRESS_FORBIDDEN),
        ("https://[::1]/a", ADDRESS_FORBIDDEN),
        (
            "https://169.254.169.254/latest/meta-data",
            ADDRESS_FORBIDDEN,
        ),
        ("https://[::ffff:169.254.169.254]/a", ADDRESS_FORBIDDEN),
        ("https://allowed.com@127.0.0.1/", INVALID_URL),
        ("https://evil.com\\@allowed.com/", INVALID_URL),
        ("https://2130706433/", INVALID_URL),
        ("https://0177.0.0.1/", INVALID_URL),
        ("https://127.1/", INVALID_URL),
        ("https://0x7f000001/", INVALID_URL),
        ("https://example.com/a\r\nX-Injected: 1", INVALID_URL),
        ("https://public.example/track", HOST_FORBIDDEN),
    ];

    for (url, expected_code) in cases {
        let err = default_fetcher
            .fetch(&ctx, FetchRequest::get(url))
            .await
            .err()
            .unwrap_or_else(|| panic!("expected URL `{url}` to be rejected"));
        assert_eq!(
            err.code(),
            expected_code,
            "unexpected failure code for URL `{url}`: {err:?}"
        );
    }

    let allowlisted = Fetcher::new(FetchPolicy {
        fetch_hosts: vec!["*.allowed.example".to_owned()],
        ..FetchPolicy::default()
    })
    .expect("build allowlisted fetcher");

    let err = allowlisted
        .fetch(&ctx, FetchRequest::get("https://denied.example/track"))
        .await
        .err()
        .expect("unlisted host must be blocked");
    assert_eq!(err.code(), HOST_FORBIDDEN);
}
