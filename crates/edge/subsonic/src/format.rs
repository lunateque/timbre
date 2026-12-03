//! Response format selection (JSON vs optional XML port) and HTTP reply builder.

use crate::SubsonicXml;
use crate::error;
use crate::model::{Envelope, Payload};
use timbre_kernel::Ctx;
use timbre_kernel::http::{Body, Request, Response};

/// Requested wire response format from the `f` query parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireFormat {
    /// OpenSubsonic JSON (`f=json`, or default when `SubsonicXml` is absent).
    Json,
    /// Legacy Subsonic XML (`f=xml`, or default when `SubsonicXml` is present).
    Xml,
    /// Explicitly refused format (including `f=jsonp`).
    Unsupported,
}

/// Parse the raw `f` parameter independent of registered ports.
#[must_use]
pub fn parse_format_param(raw: Option<&str>) -> Option<WireFormat> {
    match raw {
        None | Some("") => None,
        Some(v) if v.eq_ignore_ascii_case("json") => Some(WireFormat::Json),
        Some(v) if v.eq_ignore_ascii_case("xml") => Some(WireFormat::Xml),
        Some(_) => Some(WireFormat::Unsupported),
    }
}

/// Resolve the response format for `request` given the active ports on `ctx`.
#[must_use]
pub fn select_format(ctx: &Ctx, request: &Request) -> WireFormat {
    match parse_format_param(request.query_first("f")) {
        Some(explicit) => explicit,
        None => {
            if ctx.ports().get::<dyn SubsonicXml>().is_some() {
                WireFormat::Xml
            } else {
                WireFormat::Json
            }
        }
    }
}

/// Render a successful Subsonic response carrying `payload`.
#[must_use]
pub fn respond(ctx: &Ctx, request: &Request, payload: Payload) -> Response {
    render_envelope(ctx, request, 200, &Envelope::ok(payload))
}

/// Render a Subsonic error envelope with HTTP status 200.
#[must_use]
pub fn respond_error(ctx: &Ctx, request: &Request, code: u16, message: &str) -> Response {
    respond_error_status(ctx, request, 200, code, message)
}

/// Render a Subsonic error envelope with an explicit HTTP `status` (used for
/// HTTP 429 on throttled authentication).
#[must_use]
pub fn respond_error_status(
    ctx: &Ctx,
    request: &Request,
    status: u16,
    code: u16,
    message: &str,
) -> Response {
    render_envelope(ctx, request, status, &Envelope::err(code, message))
}

/// Render a Subsonic envelope as JSON or XML, preserving explicit failure
/// codes when XML is unavailable.
fn render_envelope(ctx: &Ctx, request: &Request, status: u16, envelope: &Envelope) -> Response {
    let is_failure = envelope.error.is_some();
    match select_format(ctx, request) {
        WireFormat::Json => json_response(status, envelope),
        WireFormat::Xml => {
            if let Some(xml) = ctx.ports().get::<dyn SubsonicXml>() {
                match xml.render(envelope) {
                    Ok(bytes) => Response::new(status)
                        .with_header("content-type", b"application/xml; charset=utf-8")
                        .with_header("cache-control", b"no-store")
                        .with_header("x-content-type-options", b"nosniff")
                        .with_body(Body::Bytes(bytes)),
                    Err(_) => json_response(
                        500,
                        &Envelope::err(error::GENERIC, "Failed to render XML response."),
                    ),
                }
            } else if is_failure {
                // Keep auth/authorization denial codes intact when XML is absent.
                json_response(status, envelope)
            } else {
                json_response(
                    status,
                    &Envelope::err(
                        error::GENERIC,
                        "XML format is not available on this server.",
                    ),
                )
            }
        }
        WireFormat::Unsupported if is_failure => json_response(status, envelope),
        WireFormat::Unsupported => json_response(
            status,
            &Envelope::err(
                error::GENERIC,
                "Requested response format is not supported.",
            ),
        ),
    }
}

fn json_response(status: u16, envelope: &Envelope) -> Response {
    let body = serde_json::to_vec(&envelope.as_json_wrapper()).unwrap_or_else(|_| {
        concat!(
            r#"{"subsonic-response":{"status":"failed","version":"1.16.1","type":"timbre","serverVersion":""#,
            env!("CARGO_PKG_VERSION"),
            r#"","openSubsonic":true,"error":{"code":0,"message":"Serialization error."}}}"#
        )
        .as_bytes()
        .to_vec()
    });
    Response::new(status)
        .with_header("content-type", b"application/json; charset=utf-8")
        .with_header("cache-control", b"no-store")
        .with_header("x-content-type-options", b"nosniff")
        .with_body(Body::Bytes(body))
}
