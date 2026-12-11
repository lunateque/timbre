//! Live loopback HTTP/1.1 integration tests for `Fetcher`: GET/HEAD/Range,
//! redirect hop limits, redirect SSRF checks and cross-origin header stripping.

mod common;

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, LOCATION, RANGE};
use http_body_util::Full;
use std::sync::{Arc, Mutex};
use timbre_edge_fetch::failures::{
    ADDRESS_FORBIDDEN, HOST_FORBIDDEN, PORT_FORBIDDEN, TOO_MANY_REDIRECTS,
};
use timbre_edge_fetch::{FetchRequest, Fetcher};
use timbre_kernel::media::ByteSpan;

#[tokio::test]
async fn get_head_and_range_requests_work_over_loopback() {
    let payload = b"0123456789abcdef".to_vec();
    let served = Arc::new(payload.clone());
    let addr = common::spawn_http_server(move |req| {
        let served = Arc::clone(&served);
        async move {
            if req.method() == http::Method::HEAD {
                return http::Response::builder()
                    .status(200)
                    .header(CONTENT_LENGTH, "999999999")
                    .header(CONTENT_TYPE, "audio/mpeg")
                    .body(Full::new(Bytes::new()))
                    .expect("head response");
            }
            if let Some(range) = req.headers().get(RANGE).and_then(|v| v.to_str().ok())
                && range == "bytes=4-9"
            {
                return http::Response::builder()
                    .status(206)
                    .header(CONTENT_TYPE, "audio/mpeg")
                    .body(Full::new(Bytes::copy_from_slice(&served[4..=9])))
                    .expect("range response");
            }
            http::Response::builder()
                .status(200)
                .header(CONTENT_TYPE, "audio/mpeg")
                .body(Full::new(Bytes::from(served.as_ref().clone())))
                .expect("get response")
        }
    })
    .await;

    let (ctx, _logs) = common::test_ctx();
    let mut policy = common::loopback_policy(&[addr.port()]);
    policy.max_bytes = 64;
    let fetcher = Fetcher::new(policy).expect("fetcher");

    let full = fetcher
        .fetch_bytes(&ctx, FetchRequest::get(format!("http://{addr}/song.mp3")))
        .await
        .expect("GET succeeds");
    assert_eq!(full.status, 200);
    assert_eq!(full.content_type.as_deref(), Some("audio/mpeg"));
    assert_eq!(full.bytes, payload);

    let span = ByteSpan::new(4, 9).expect("valid span");
    let partial = fetcher
        .fetch_bytes(
            &ctx,
            FetchRequest::get(format!("http://{addr}/song.mp3")).with_range(span),
        )
        .await
        .expect("Range GET succeeds");
    assert_eq!(partial.status, 206);
    assert_eq!(partial.bytes, b"456789");

    // HEAD transfers 0 body bytes even when declared Content-Length exceeds max_bytes.
    let head = fetcher
        .fetch(&ctx, FetchRequest::head(format!("http://{addr}/song.mp3")))
        .await
        .expect("HEAD succeeds");
    assert_eq!(head.status, 200);
    assert_eq!(head.content_length, Some(999_999_999));
    let head_bytes = timbre_edge_fetch::collect_chunks(head.body)
        .await
        .expect("empty HEAD stream");
    assert_eq!(head_bytes, Vec::<u8>::new());
}

#[tokio::test]
async fn redirect_chain_allows_five_hops_and_rejects_sixth() {
    let addr = common::spawn_http_server(|req| async move {
        let (status, next) = match req.uri().path() {
            "/hop0" => (301, Some("/hop1")),
            "/hop1" => (302, Some("/hop2")),
            "/hop2" => (303, Some("/hop3")),
            "/hop3" => (307, Some("/hop4")),
            "/hop4" => (308, Some("/hop5")),
            "/hop5" => return common::bytes_response(200, "arrived-after-5"),
            "/too-deep0" => (302, Some("/hop0")),
            _ => return common::bytes_response(404, "missing"),
        };
        http::Response::builder()
            .status(status)
            .header(LOCATION, next.expect("location"))
            .body(Full::new(Bytes::new()))
            .expect("redirect response")
    })
    .await;

    let (ctx, _logs) = common::test_ctx();
    let fetcher = Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher");

    let ok = fetcher
        .fetch_bytes(&ctx, FetchRequest::get(format!("http://{addr}/hop0")))
        .await
        .expect("5 hops succeed");
    assert_eq!(ok.status, 200);
    assert_eq!(ok.bytes, b"arrived-after-5");
    assert_eq!(ok.final_url.expose(), &format!("http://{addr}/hop5"));

    // 6 hops (/too-deep0 -> /hop0 -> ... -> /hop5) must fail.
    let err = fetcher
        .fetch_bytes(&ctx, FetchRequest::get(format!("http://{addr}/too-deep0")))
        .await
        .err()
        .expect("6th redirect hop must be refused");
    assert_eq!(err.code(), TOO_MANY_REDIRECTS);
}

#[tokio::test]
async fn redirect_to_private_ip_or_disallowed_port_or_host_is_refused() {
    let addr = common::spawn_http_server(|req| async move {
        let target = match req.uri().path() {
            "/to-metadata" => "http://169.254.169.254/latest/meta-data",
            "/to-rfc1918" => "http://10.0.0.1/internal",
            "/to-bad-port" => "http://127.0.0.1:9999/secret",
            "/to-unlisted" => "http://other.example/secret",
            _ => return common::bytes_response(404, "missing"),
        };
        http::Response::builder()
            .status(302)
            .header(LOCATION, target)
            .body(Full::new(Bytes::new()))
            .expect("redirect")
    })
    .await;

    let (ctx, _logs) = common::test_ctx();
    let fetcher = Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher");

    let meta_err = fetcher
        .fetch(
            &ctx,
            FetchRequest::get(format!("http://{addr}/to-metadata")),
        )
        .await
        .err()
        .expect("metadata redirect blocked");
    assert_eq!(meta_err.code(), ADDRESS_FORBIDDEN);

    let rfc_err = fetcher
        .fetch(&ctx, FetchRequest::get(format!("http://{addr}/to-rfc1918")))
        .await
        .err()
        .expect("RFC 1918 redirect blocked");
    assert_eq!(rfc_err.code(), ADDRESS_FORBIDDEN);

    let port_err = fetcher
        .fetch(
            &ctx,
            FetchRequest::get(format!("http://{addr}/to-bad-port")),
        )
        .await
        .err()
        .expect("unlisted port redirect blocked");
    assert_eq!(port_err.code(), PORT_FORBIDDEN);

    let mut host_policy = common::loopback_policy(&[addr.port()]);
    host_policy.fetch_hosts = vec!["127.0.0.1".to_owned()];
    let host_fetcher = Fetcher::new(host_policy).expect("host fetcher");
    let host_err = host_fetcher
        .fetch(
            &ctx,
            FetchRequest::get(format!("http://{addr}/to-unlisted")),
        )
        .await
        .err()
        .expect("unlisted host redirect blocked");
    assert_eq!(host_err.code(), HOST_FORBIDDEN);
}

#[tokio::test]
async fn cross_origin_redirect_strips_authorization_and_plugin_headers() {
    let dest_headers: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let dest_capture = Arc::clone(&dest_headers);
    let dest_addr = common::spawn_http_server(move |req| {
        let capture = Arc::clone(&dest_capture);
        async move {
            let captured: Vec<(String, String)> = req
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()))
                .collect();
            *capture.lock().expect("lock") = captured;
            common::bytes_response(200, "from-dest-origin")
        }
    })
    .await;

    let origin_headers: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let origin_capture = Arc::clone(&origin_headers);
    let origin_addr = common::spawn_http_server(move |req| {
        let capture = Arc::clone(&origin_capture);
        async move {
            match req.uri().path() {
                "/to-other" => http::Response::builder()
                    .status(302)
                    .header(LOCATION, format!("http://{dest_addr}/target"))
                    .body(Full::new(Bytes::new()))
                    .expect("redirect to dest"),
                "/same-start" => http::Response::builder()
                    .status(302)
                    .header(LOCATION, "/same-end")
                    .body(Full::new(Bytes::new()))
                    .expect("same-origin redirect"),
                "/same-end" => {
                    let captured: Vec<(String, String)> = req
                        .headers()
                        .iter()
                        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()))
                        .collect();
                    *capture.lock().expect("lock") = captured;
                    common::bytes_response(200, "same-origin-ok")
                }
                _ => common::bytes_response(404, "missing"),
            }
        }
    })
    .await;

    let (ctx, _logs) = common::test_ctx();
    let fetcher = Fetcher::new(common::loopback_policy(&[
        origin_addr.port(),
        dest_addr.port(),
    ]))
    .expect("fetcher");

    let req = FetchRequest::get(format!("http://{origin_addr}/to-other"))
        .with_header("Authorization", "Bearer top-secret-token")
        .with_header("X-Plugin-Session", "session-xyz");
    let resp = fetcher
        .fetch_bytes(&ctx, req)
        .await
        .expect("cross-origin ok");
    assert_eq!(resp.bytes, b"from-dest-origin");

    let captured_dest = dest_headers.lock().expect("lock").clone();
    assert!(
        !captured_dest
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(AUTHORIZATION.as_str())),
        "Authorization leaked across origins: {captured_dest:?}"
    );
    assert!(
        !captured_dest
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("x-plugin-session")),
        "custom plugin header leaked across origins: {captured_dest:?}"
    );

    // Same-origin redirect keeps plugin headers intact.
    let same_req = FetchRequest::get(format!("http://{origin_addr}/same-start"))
        .with_header("Authorization", "Bearer same-origin-token");
    let same_resp = fetcher
        .fetch_bytes(&ctx, same_req)
        .await
        .expect("same-origin ok");
    assert_eq!(same_resp.bytes, b"same-origin-ok");
    let captured_same = origin_headers.lock().expect("lock").clone();
    assert!(
        captured_same.iter().any(
            |(k, v)| k.eq_ignore_ascii_case("authorization") && v == "Bearer same-origin-token"
        ),
        "same-origin redirect dropped Authorization: {captured_same:?}"
    );
}

#[tokio::test]
async fn localhost_falls_back_across_dns_records_to_ipv4_listener() {
    let addr =
        common::spawn_http_server(|_req| async move { common::bytes_response(200, "dual-ok") })
            .await;

    let (ctx, _logs) = common::test_ctx();
    let fetcher = Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher");
    let resp = fetcher
        .fetch_bytes(
            &ctx,
            FetchRequest::get(format!("http://localhost:{}/track.mp3", addr.port())),
        )
        .await
        .expect("localhost should connect via IPv4 even if ::1 fails");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.bytes, b"dual-ok");
}

#[tokio::test]
async fn any_public_host_skips_the_allowlist_but_not_the_address_checks() {
    let addr = common::spawn_http_server(|_req| async move {
        common::bytes_response(200, Bytes::from_static(b"station"))
    })
    .await;
    let (ctx, _logs) = common::test_ctx();
    let url = format!("http://{addr}/live");

    let mut listed_only = common::loopback_policy(&[addr.port()]);
    listed_only.fetch_hosts = Vec::new();
    let err = Fetcher::new(listed_only.clone())
        .expect("fetcher")
        .fetch_bytes(&ctx, FetchRequest::get(url.clone()))
        .await
        .err()
        .expect("an empty allowlist refuses the host");
    assert_eq!(err.code(), HOST_FORBIDDEN);

    let mut open = listed_only;
    open.any_public_host = true;
    let fetcher = Fetcher::new(open.clone()).expect("fetcher");
    let body = fetcher
        .fetch_bytes(&ctx, FetchRequest::get(url))
        .await
        .expect("any host is accepted");
    assert_eq!(body.bytes, b"station");

    open.allow_loopback_for_tests = false;
    let err = Fetcher::new(open)
        .expect("fetcher")
        .fetch_bytes(&ctx, FetchRequest::get(format!("http://{addr}/live")))
        .await
        .err()
        .expect("loopback stays forbidden");
    assert_eq!(err.code(), ADDRESS_FORBIDDEN);
}
