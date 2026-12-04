use super::*;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use timbre_kernel::credential::CredentialKind;
use timbre_kernel::http::{Body, Method};
use timbre_kernel::{Format, LogFilter, Logger, Registry, ThreadRuntime};

fn req(headers: &[(&str, &[u8])], from_trusted_proxy: bool) -> Request {
    Request {
        method: Method::Get,
        path: "/api/v1/auth/me".to_owned(),
        param: None,
        params: Vec::new(),
        query: Vec::new(),
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_vec()))
            .collect(),
        peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4533),
        client: IpAddr::V4(Ipv4Addr::LOCALHOST),
        from_trusted_proxy,
        body: Body::Empty,
    }
}

fn dummy_ctx() -> Ctx {
    let kernel = Registry::new().finish(
        Logger::new(
            LogFilter::default(),
            Format::Json,
            Box::new(Vec::<u8>::new()),
            || std::time::SystemTime::UNIX_EPOCH,
        ),
        Arc::new(ThreadRuntime::new()),
    );
    Ctx::root(&kernel)
}

#[test]
fn extracts_api_key_bearer_and_trusted_forwarded_credentials() {
    assert!(matches!(
        extract_credential(&req(&[("x-timbre-key", b"k_123")], false)),
        Extraction::One(Credential::ApiKey(k)) if k.expose() == "k_123"
    ));
    assert!(matches!(
        extract_credential(&req(&[("authorization", b"ApiKey k_456")], false)),
        Extraction::One(Credential::ApiKey(k)) if k.expose() == "k_456"
    ));
    assert!(matches!(
        extract_credential(&req(&[("authorization", b"apikey k_low")], false)),
        Extraction::One(Credential::ApiKey(k)) if k.expose() == "k_low"
    ));
    assert!(matches!(
        extract_credential(&req(&[("authorization", b"Bearer jwt.tok.sig")], false)),
        Extraction::One(Credential::Bearer(t)) if t.expose() == "jwt.tok.sig"
    ));
    assert!(matches!(
        extract_credential(&req(&[("authorization", b"bearer tok")], false)),
        Extraction::One(Credential::Bearer(t)) if t.expose() == "tok"
    ));
    assert!(matches!(
        extract_credential(&req(&[("remote-user", b"alice")], true)),
        Extraction::One(Credential::Forwarded { user }) if user == "alice"
    ));
    assert!(matches!(
        extract_credential(&req(&[("x-forwarded-user", b"  bob ")], true)),
        Extraction::One(Credential::Forwarded { user }) if user == "bob"
    ));
    // Matching Remote-User and X-Forwarded-User from a trusted proxy agree.
    assert!(matches!(
        extract_credential(
            &req(&[("remote-user", b"alice"), ("x-forwarded-user", b" alice ")], true)
        ),
        Extraction::One(Credential::Forwarded { user }) if user == "alice"
    ));
}

#[test]
fn untrusted_forwarded_headers_are_ignored() {
    assert!(matches!(
        extract_credential(&req(&[("remote-user", b"alice")], false)),
        Extraction::None
    ));
    assert!(matches!(
        extract_credential(&req(&[("x-forwarded-user", b"alice")], false)),
        Extraction::None
    ));
    // Untrusted spoofed Remote-User does not conflict with a real X-Timbre-Key.
    assert!(matches!(
        extract_credential(
            &req(&[("remote-user", b"spoof"), ("x-timbre-key", b"real_key")], false)
        ),
        Extraction::One(Credential::ApiKey(k)) if k.expose() == "real_key"
    ));
}

#[test]
fn conflicting_and_malformed_headers_behave_strictly() {
    for (headers, trusted) in [
        (
            vec![
                ("x-timbre-key", &b"a"[..]),
                ("authorization", &b"Bearer b"[..]),
            ],
            false,
        ),
        (
            vec![
                ("authorization", &b"Bearer a"[..]),
                ("authorization", &b"Bearer b"[..]),
            ],
            false,
        ),
        (
            vec![("x-timbre-key", &b"a"[..]), ("x-timbre-key", &b"a"[..])],
            false,
        ),
        (
            vec![("x-timbre-key", &b"a"[..]), ("remote-user", &b"alice"[..])],
            true,
        ),
        (
            vec![
                ("remote-user", &b"alice"[..]),
                ("x-forwarded-user", &b"bob"[..]),
            ],
            true,
        ),
        (
            vec![("remote-user", &b"alice"[..]), ("remote-user", &b"bob"[..])],
            true,
        ),
        (
            vec![
                ("remote-user", &b"alice"[..]),
                ("remote-user", &b"alice"[..]),
            ],
            true,
        ),
        (
            vec![
                ("x-forwarded-user", &b"alice"[..]),
                ("x-forwarded-user", &b"alice"[..]),
            ],
            true,
        ),
        (
            vec![
                ("authorization", &b"Basic dXNlcjpwYXNz"[..]),
                ("x-timbre-key", &b"a"[..]),
            ],
            false,
        ),
    ] {
        assert!(
            matches!(
                extract_credential(&req(&headers, trusted)),
                Extraction::Conflict
            ),
            "expected conflict for {headers:?} (trusted={trusted})"
        );
    }

    for (headers, trusted) in [
        (vec![("authorization", &b"Basic dXNlcjpwYXNz"[..])], false),
        (vec![("authorization", &b"Bearer "[..])], false),
        (vec![("authorization", &b"Bearer  two_spaces"[..])], false),
        (vec![("authorization", &b"Bearer tok extra"[..])], false),
        (vec![("authorization", &b"Bearer \xff"[..])], false),
        (vec![("authorization", &b"Bearer tok\x07"[..])], false),
        (vec![("authorization", &b"ApiKey tok\x7f"[..])], false),
        (
            vec![("authorization", "Bearer caf\u{00e9}".as_bytes())],
            false,
        ),
        (vec![("x-timbre-key", &b"   "[..])], false),
        (vec![("x-timbre-key", &b"\xff"[..])], false),
        (vec![("x-timbre-key", &b"key with space"[..])], false),
        (vec![("x-timbre-key", &b"key\x00nul"[..])], false),
        (vec![("x-timbre-key", "caf\u{00e9}".as_bytes())], false),
        (vec![("remote-user", &b"   "[..])], true),
        (vec![("remote-user", &b"\xff"[..])], true),
    ] {
        assert!(
            matches!(
                extract_credential(&req(&headers, trusted)),
                Extraction::None
            ),
            "expected None for {headers:?} (trusted={trusted})"
        );
    }
}

#[test]
fn denial_rendering_maps_status_codes_headers_and_json_envelope() {
    let ctx = dummy_ctx();
    let request = req(&[], false);
    let cases = [
        (Denial::Missing, 401u16, "api.unauthorized", true),
        (Denial::Conflict, 401, "api.auth_conflict", true),
        (Denial::Rejected, 401, "api.unauthorized", true),
        (
            Denial::Unsupported(CredentialKind::Bearer),
            401,
            "api.auth_unsupported",
            true,
        ),
        (Denial::Throttled, 429, "api.throttled", false),
        (
            Denial::Forbidden(crate::LISTEN),
            403,
            "api.forbidden",
            false,
        ),
    ];
    for (denial, expected_status, expected_code, has_www_auth) in cases {
        let resp = deny(&ctx, &request, denial);
        assert_eq!(resp.status, expected_status);
        assert_eq!(
            resp.header("content-type"),
            Some(b"application/json; charset=utf-8".as_slice())
        );
        assert_eq!(resp.header("cache-control"), Some(b"no-store".as_slice()));
        assert_eq!(
            resp.header("www-authenticate"),
            has_www_auth.then_some(WWW_AUTHENTICATE_VALUE)
        );
        let parsed: serde_json::Value =
            serde_json::from_slice(resp.body.as_bytes().expect("body")).expect("json");
        assert_eq!(parsed["error"]["code"], expected_code);
        assert!(
            parsed["error"]["message"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }
}
