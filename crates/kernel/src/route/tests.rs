use super::*;
use crate::{Ctx, Format, LogFilter, Logger, ThreadRuntime, block_on, http::Body};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

// Each handler echoes its own name in the body, so tests identify the
// matched route by what it answers, never by comparing function pointers.
fn alpha(_: Ctx, _: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async { Ok(Response::new(200).with_body(Body::text("alpha"))) })
}

fn beta(_: Ctx, _: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async { Ok(Response::new(200).with_body(Body::text("beta"))) })
}

fn table(patterns: &[(Method, &'static str, Guard, RouteHandler)]) -> RouteTable {
    let mut table = RouteTable::default();
    for (method, pattern, guard, handler) in patterns {
        table
            .add(*method, pattern, *guard, *handler)
            .unwrap_or_else(|_| panic!("pattern {pattern} must register"));
    }
    table
}

fn answer(table: &RouteTable, method: Method, path: &str) -> (String, Option<String>) {
    match table.find(method, path) {
        RouteMatch::Found(found) => {
            let handler = found.handler();
            let kernel = RegistryStub::kernel();
            let request = Request {
                method,
                path: path.to_owned(),
                param: found.param().map(str::to_owned),
                params: found.params().to_vec(),
                query: Vec::new(),
                headers: Vec::new(),
                peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1),
                client: IpAddr::V4(Ipv4Addr::LOCALHOST),
                from_trusted_proxy: false,
                body: Body::Empty,
            };
            let response = block_on(handler(Ctx::root(&kernel), request)).expect("handler ok");
            let bytes = response.body.as_bytes().expect("in-memory body").to_vec();
            (
                String::from_utf8(bytes).expect("utf-8 marker"),
                found.param().map(str::to_owned),
            )
        }
        RouteMatch::MethodNotAllowed => ("405".to_owned(), None),
        RouteMatch::NotFound => ("404".to_owned(), None),
    }
}

// A minimal kernel to hand a `Ctx` to a handler.
struct RegistryStub;

impl RegistryStub {
    fn kernel() -> Arc<crate::Kernel> {
        crate::Registry::new().finish(
            Logger::new(
                LogFilter::default(),
                Format::Json,
                Box::new(Vec::<u8>::new()),
                || std::time::SystemTime::UNIX_EPOCH,
            ),
            Arc::new(ThreadRuntime::new()),
        )
    }
}

#[test]
fn literal_routes_match_and_captures_return_their_segment() {
    let table = table(&[
        (Method::Get, "/hello", Guard::Public, alpha),
        (Method::Get, "/rest/{method}", Guard::Public, beta),
    ]);
    assert_eq!(
        answer(&table, Method::Get, "/hello"),
        ("alpha".to_owned(), None)
    );
    assert_eq!(
        answer(&table, Method::Get, "/rest/ping"),
        ("beta".to_owned(), Some("ping".to_owned()))
    );
}

#[test]
fn a_literal_wins_over_a_capture_at_the_same_depth() {
    // Registered later, so first-match-by-order would pick the capture.
    let table = table(&[
        (Method::Get, "/rest/{method}", Guard::Public, beta),
        (Method::Get, "/rest/ping", Guard::Public, alpha),
    ]);
    assert_eq!(
        answer(&table, Method::Get, "/rest/ping"),
        ("alpha".to_owned(), None)
    );
}

#[test]
fn other_methods_and_paths_answer_405_and_404() {
    let table = table(&[(Method::Get, "/hello", Guard::Public, alpha)]);
    assert_eq!(
        answer(&table, Method::Post, "/hello"),
        ("405".to_owned(), None)
    );
    assert_eq!(
        answer(&table, Method::Get, "/goodbye"),
        ("404".to_owned(), None)
    );
    assert_eq!(
        answer(&table, Method::Get, "/hello/deep"),
        ("404".to_owned(), None)
    );
}

#[test]
fn a_duplicate_route_is_taken_and_a_malformed_pattern_is_invalid() {
    let mut table = RouteTable::default();
    table
        .add(Method::Get, "/hello", Guard::Public, alpha)
        .expect("first");
    let duplicate = table
        .add(Method::Get, "/hello", Guard::Public, beta)
        .expect_err("the same method and pattern twice");
    assert_eq!(duplicate.code(), crate::failures::ROUTE_TAKEN);
    // Another method on the same pattern is a different route.
    table
        .add(Method::Post, "/hello", Guard::Public, beta)
        .expect("other method");
    let bad: [&'static str; 6] = [
        "hello",
        "/hello//world",
        "/{x}/{x}",
        "/{Bad}",
        "{}",
        "/hello/{x}y",
    ];
    for pattern in bad {
        let error = table
            .add(Method::Get, pattern, Guard::Public, alpha)
            .expect_err("malformed pattern");
        assert_eq!(
            error.code(),
            crate::failures::ROUTE_INVALID,
            "for {pattern}"
        );
    }
}

#[test]
fn mid_path_and_multi_segment_captures_extract_named_params_and_detect_conflicts() {
    let mut tbl = table(&[
        (
            Method::Get,
            "/api/v1/artists/{id}/tracks",
            Guard::Public,
            alpha,
        ),
        (
            Method::Put,
            "/api/v1/favorites/{kind}/{id}",
            Guard::Public,
            beta,
        ),
    ]);
    let RouteMatch::Found(found) = tbl.find(Method::Get, "/api/v1/artists/42/tracks") else {
        panic!("mid-path capture must match");
    };
    assert_eq!(found.param(), Some("42"));
    assert_eq!(found.params(), &[("id".to_owned(), "42".to_owned())]);

    let RouteMatch::Found(fav) = tbl.find(Method::Put, "/api/v1/favorites/track/99") else {
        panic!("multi-param route must match");
    };
    assert_eq!(fav.param(), Some("99"));
    assert_eq!(
        fav.params(),
        &[
            ("kind".to_owned(), "track".to_owned()),
            ("id".to_owned(), "99".to_owned()),
        ]
    );
    // Same literal/capture shape with different param names collides.
    let taken = tbl
        .add(
            Method::Get,
            "/api/v1/artists/{artist}/tracks",
            Guard::Public,
            beta,
        )
        .expect_err("ambiguous shape must fail");
    assert_eq!(taken.code(), crate::failures::ROUTE_TAKEN);
}

#[test]
fn literal_segments_beat_captures_at_the_earliest_differing_position() {
    let tbl = table(&[
        (Method::Get, "/api/v1/library/{id}", Guard::Public, beta),
        (Method::Get, "/api/v1/library/scan", Guard::Public, alpha),
        (Method::Get, "/a/{y}/c", Guard::Public, beta),
        (Method::Get, "/a/b/{x}", Guard::Public, alpha),
    ]);
    assert_eq!(
        answer(&tbl, Method::Get, "/api/v1/library/scan"),
        ("alpha".to_owned(), None)
    );
    assert_eq!(
        answer(&tbl, Method::Get, "/a/b/c"),
        ("alpha".to_owned(), Some("c".to_owned()))
    );
    // Reversed registration order yields the exact same winner.
    let rev = table(&[
        (Method::Get, "/api/v1/library/scan", Guard::Public, alpha),
        (Method::Get, "/api/v1/library/{id}", Guard::Public, beta),
        (Method::Get, "/a/b/{x}", Guard::Public, alpha),
        (Method::Get, "/a/{y}/c", Guard::Public, beta),
    ]);
    assert_eq!(
        answer(&rev, Method::Get, "/api/v1/library/scan"),
        ("alpha".to_owned(), None)
    );
    assert_eq!(
        answer(&rev, Method::Get, "/a/b/c"),
        ("alpha".to_owned(), Some("c".to_owned()))
    );
}

#[test]
fn literal_on_one_method_does_not_shadow_capture_on_another_method() {
    let tbl = table(&[
        (Method::Get, "/foo/bar", Guard::Public, alpha),
        (Method::Post, "/foo/{id}", Guard::Public, beta),
    ]);
    assert_eq!(
        answer(&tbl, Method::Get, "/foo/bar"),
        ("alpha".to_owned(), None)
    );
    assert_eq!(
        answer(&tbl, Method::Post, "/foo/bar"),
        ("beta".to_owned(), Some("bar".to_owned()))
    );
    assert_eq!(
        answer(&tbl, Method::Delete, "/foo/bar"),
        ("405".to_owned(), None)
    );
}
