//! The protections we rely on from hyper/httparse, pinned on the raw wire
//! rather than trusted from their changelogs: if a future upgrade starts
//! accepting any of these, the test says so.

mod support;

use support::TestServer;
use support::request_with;

/// Two differing `Content-Length` values describe one body two ways: hyper
/// refuses the request outright (the CVE-2020-11981 class) instead of
/// guessing, so no reader downstream can disagree about the body's end.
#[test]
fn duplicate_differing_content_lengths_are_400() {
    let server = TestServer::start(|_| {});
    let request = request_with(
        "GET",
        "/echo",
        &[
            "content-length: 5".to_owned(),
            "content-length: 6".to_owned(),
        ],
        "hello",
    );
    assert!(
        server.status_line(&request).starts_with("HTTP/1.1 400"),
        "a self-contradictory framing is refused"
    );
    // Two agreeing values are one value stated twice, which RFC 9110 allows.
    let same = request_with(
        "GET",
        "/echo",
        &[
            "content-length: 5".to_owned(),
            "content-length: 5".to_owned(),
        ],
        "hello",
    );
    assert!(
        server.status_line(&same).starts_with("HTTP/1.1 200"),
        "agreeing duplicates stay acceptable"
    );
    server.stop();
}

/// A `Transfer-Encoding` whose last coding is not `chunked` (here the
/// list form `chunked, gzip`) cannot frame the body: hyper answers 400
/// rather than trusting a decoding it never implements.
#[test]
fn a_transfer_encoding_that_is_not_chunked_is_400() {
    let server = TestServer::start(|_| {});
    let request = request_with(
        "GET",
        "/echo",
        &["transfer-encoding: chunked, gzip".to_owned()],
        "0\r\n\r\n",
    );
    let answer = server.status_line(&request);
    assert!(
        answer.is_empty() || answer.starts_with("HTTP/1.1 400"),
        "a `TE: chunked, gzip` head is refused or closed, never framed: {answer}"
    );
    server.stop();
}

/// An obsolete line fold (a header continued on a SP/HT-starting line, the
/// CVE-2021-40438 class) is refused in requests: httparse's
/// `allow_obsolete_multiline_headers_in_responses` cannot smuggle a folded
/// header past a front end that would not fold it back.
#[test]
fn an_obsolete_line_fold_is_400() {
    let server = TestServer::start(|_| {});
    let answer = server.roundtrip(
        "GET /echo HTTP/1.1\r\nhost: timbre.test\r\n x-folded\r\nconnection: close\r\n\r\n",
    );
    let first = answer.lines().next().unwrap_or_default();
    assert!(
        answer.is_empty() || first.starts_with("HTTP/1.1 400"),
        "a continuation line is refused: {answer:?}"
    );
    server.stop();
}

/// A percent-decoded NUL byte in the path is refused (the CVE-2010-2263
/// class): a string with an embedded terminator is not a resource name.
#[test]
fn a_nul_byte_in_the_path_is_400() {
    let server = TestServer::start(|_| {});
    for target in ["/a%00b", "/rest/%00", "/echo%00.txt"] {
        let answer = server.status_line(&request_with("GET", target, &[], ""));
        assert!(
            answer.starts_with("HTTP/1.1 400"),
            "{target} decodes to a path with a NUL in it: {answer}"
        );
    }
    server.stop();
}

/// An encoded slash: this edge splits on unencoded `/` BEFORE percent-decoding
/// each segment, and refuses (`400`) any segment whose decoded text contains
/// `/`. `%2F`/`%2f` can never act as a segment delimiter to traverse routes or
/// bypass reverse-proxy path ACLs, while double-encoded `%252F` decodes once
/// to the literal text `%2F`.
#[test]
fn an_encoded_slash_in_a_path_segment_is_400() {
    let server = TestServer::start(|_| {});
    for target in [
        "/rest/a%2Fb",
        "/rest/a%2fb",
        "/%2Fecho",
        "/items/x%2F..%2F..%2Fecho",
    ] {
        let answer = server.status_line(&request_with("GET", target, &[], ""));
        assert!(
            answer.starts_with("HTTP/1.1 400"),
            "{target} contains an encoded slash and must be 400: {answer}"
        );
    }
    // A capture keeps everything else intact: `%252F` decodes once to the
    // literal text `%2F` (double encoding stays one safe layer deep).
    assert_eq!(
        server.body(&request_with("GET", "/rest/a%252Fb", &[], "")),
        "a%2Fb",
        "double encoding decodes exactly once"
    );
    server.stop();
}
