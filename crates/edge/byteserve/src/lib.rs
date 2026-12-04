//! Std-only HTTP byte serving for [`Asset`] and [`Transcoded`] responses.

#![warn(missing_docs)]

pub mod cond;
pub mod date;
pub mod disposition;
#[cfg(feature = "fuzzing")]
pub mod fuzzing;
pub mod range;

pub use cond::if_none_match_etag;

use cond::{
    format_strong_etag, has_if_none_match, if_modified_since, if_none_match,
    if_range_allows_partial,
};
use date::format_http_date;
use disposition::format_attachment;
use range::{RangeResult, parse_range};
use timbre_kernel::http::{Body, Method, Request, Response};
use timbre_kernel::media::{Asset, Outcome, RangeAsk, Transcoded};

/// Per-request options for [`serve_asset`].
#[derive(Clone, Debug, Default)]
pub struct ServeOptions {
    /// Optional client label passed through to the audio request log.
    pub client: Option<String>,
    /// When set, attach an RFC 5987 `Content-Disposition: attachment` header.
    pub download_filename: Option<String>,
}

/// Evaluate RFC 9110 conditionals and `Range` against `asset`, consume `asset`
/// via [`Asset::deliver`], and build the HTTP response.
#[must_use]
pub fn serve_asset(request: &Request, asset: Box<dyn Asset>, opts: &ServeOptions) -> Response {
    let meta = asset.meta().clone();
    let etag = format_strong_etag(&meta.validator);
    let last_modified = format_http_date(meta.modified);
    let client = opts.client.as_deref();
    let is_head = request.method == Method::Head;
    let is_get_or_head = matches!(request.method, Method::Get | Method::Head);

    // RFC 9110 section 13.2.2: If-None-Match takes precedence over
    // If-Modified-Since; on non-GET/HEAD methods a match answers 412 and
    // If-Modified-Since / Range are ignored.
    if has_if_none_match(&request.headers) {
        if if_none_match(&request.headers, &meta.validator) {
            drop(asset.deliver(Outcome::NotModified, RangeAsk::None, client));
            let status = if is_get_or_head { 304 } else { 412 };
            return Response::new(status)
                .with_header("etag", etag.as_bytes())
                .with_header("last-modified", last_modified.as_bytes())
                .with_header("cache-control", b"private, no-cache")
                .with_header("x-content-type-options", b"nosniff");
        }
    } else if is_get_or_head && if_modified_since(&request.headers, meta.modified) {
        drop(asset.deliver(Outcome::NotModified, RangeAsk::None, client));
        return Response::new(304)
            .with_header("etag", etag.as_bytes())
            .with_header("last-modified", last_modified.as_bytes())
            .with_header("cache-control", b"private, no-cache")
            .with_header("x-content-type-options", b"nosniff");
    }

    let range_result = if !is_get_or_head {
        RangeResult::Ignored(RangeAsk::None)
    } else if if_range_allows_partial(&request.headers, &meta.validator) {
        parse_range(&request.headers, meta.size)
    } else {
        // Record what was asked while serving full 200.
        match parse_range(&request.headers, meta.size) {
            RangeResult::Ignored(ask) | RangeResult::Unsatisfiable(ask) => {
                RangeResult::Ignored(ask)
            }
            RangeResult::Satisfied(span) => RangeResult::Ignored(RangeAsk::Single(span)),
        }
    };

    match range_result {
        RangeResult::Unsatisfiable(asked) => {
            drop(asset.deliver(Outcome::Unsatisfiable, asked, client));
            let content_range = format!("bytes */{}", meta.size);
            Response::new(416)
                .with_header("content-range", content_range.as_bytes())
                .with_header("etag", etag.as_bytes())
                .with_header("last-modified", last_modified.as_bytes())
                .with_header("cache-control", b"private, no-cache")
                .with_header("x-content-type-options", b"nosniff")
        }
        RangeResult::Satisfied(span) => {
            let asked = RangeAsk::Single(span);
            let content_range = format!("bytes {}-{}/{}", span.start(), span.end(), meta.size);
            let body = deliver_body(asset, is_head, Outcome::Partial(span), asked, client);
            asset_response(
                206,
                &meta,
                span.len(),
                Some(&content_range),
                &etag,
                &last_modified,
                opts,
                body,
            )
        }
        RangeResult::Ignored(asked) => {
            let body = deliver_body(asset, is_head, Outcome::Full, asked, client);
            asset_response(
                200,
                &meta,
                meta.size,
                None,
                &etag,
                &last_modified,
                opts,
                body,
            )
        }
    }
}

fn deliver_body(
    asset: Box<dyn Asset>,
    is_head: bool,
    outcome: Outcome,
    asked: RangeAsk,
    client: Option<&str>,
) -> Body {
    if is_head {
        drop(asset.deliver(Outcome::HeadOnly, asked, client));
        Body::Empty
    } else {
        match asset.deliver(outcome, asked, client) {
            Some(stream) => Body::Stream(stream),
            None => Body::Empty,
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared 200/206 response builder avoids duplicating header wiring"
)]
fn asset_response(
    status: u16,
    meta: &timbre_kernel::media::AssetMeta,
    length: u64,
    content_range: Option<&str>,
    etag: &str,
    last_modified: &str,
    opts: &ServeOptions,
    body: Body,
) -> Response {
    let len = length.to_string();
    let mut resp = Response::new(status)
        .with_header("content-type", meta.mime.as_bytes())
        .with_header("content-length", len.as_bytes())
        .with_header("accept-ranges", b"bytes")
        .with_header("etag", etag.as_bytes())
        .with_header("last-modified", last_modified.as_bytes())
        .with_header("cache-control", b"private, no-cache")
        .with_header("x-content-type-options", b"nosniff")
        .with_body(body);
    if let Some(range) = content_range {
        resp = resp.with_header("content-range", range.as_bytes());
    }
    if let Some(name) = opts.download_filename.as_deref() {
        let disp = format_attachment(name);
        resp = resp.with_header("content-disposition", disp.as_bytes());
    }
    resp
}

/// Turn a [`Transcoded`] stream (or `head_only` probe) into an HTTP `200 OK`
/// response with `Accept-Ranges: none`, `Cache-Control: no-store`, no `ETag`,
/// `X-Content-Type-Options: nosniff`, and `X-Timbre-Start-Ms`.
#[must_use]
pub fn serve_transcoded(transcoded: Transcoded, head_only: bool) -> Response {
    let start_ms = u64::try_from(transcoded.actual_start.as_millis())
        .unwrap_or(u64::MAX)
        .to_string();
    let mut resp = Response::new(200)
        .with_header("content-type", transcoded.mime.as_bytes())
        .with_header("accept-ranges", b"none")
        .with_header("cache-control", b"no-store")
        .with_header("x-content-type-options", b"nosniff")
        .with_header("x-timbre-start-ms", start_ms.as_bytes());
    if let Some(len) = transcoded.content_length {
        let len_text = len.to_string();
        resp = resp.with_header("content-length", len_text.as_bytes());
    }
    if head_only {
        resp
    } else {
        match transcoded.body {
            Some(stream) => resp.with_body(Body::Stream(stream)),
            None => resp,
        }
    }
}
