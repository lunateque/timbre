//! Internet radio stations, their shared live streams and current titles.

use crate::support::{ApiError, blocking_response, from_failure, path_param};
use timbre_edge_api::convert::page_wire;
use timbre_edge_api::envelope::{json_created, json_ok, no_content, parse_json_body};
use timbre_edge_api::model_radio::{StationRequest, now_playing_wire, station_wire};
use timbre_edge_api::params;
use timbre_kernel::http::{Body, Request, Response};
use timbre_kernel::radio::{NewStation, Radio, StationUpdate};
use timbre_kernel::{BoxFuture, Ctx, Cursor, Fallible, MAX_PAGE_LIMIT, PageRequest};

fn radio(ctx: &Ctx) -> Result<std::sync::Arc<dyn Radio>, ApiError> {
    ctx.ports()
        .get::<dyn Radio>()
        .ok_or_else(|| ApiError::unavailable("Internet radio is not available."))
}

/// `GET /api/v1/radio/stations`.
pub(crate) fn list(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let radio = radio(ctx)?;
        let (offset, limit) = params::page_params(req, MAX_PAGE_LIMIT)?;
        let cursor = (offset > 0).then(|| Cursor::new(offset.to_string()));
        let page = radio.list(
            ctx,
            PageRequest {
                limit,
                cursor: cursor.as_ref(),
            },
        )?;
        Ok(json_ok(&page_wire(page, offset, limit, station_wire)))
    })
}

/// `POST /api/v1/radio/stations`.
pub(crate) fn create(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let radio = radio(ctx)?;
        let body: StationRequest = parse_json_body(req)?;
        let station = radio.create(
            ctx,
            &NewStation {
                name: &body.name,
                stream_url: &body.stream_url,
                homepage_url: body.homepage_url.as_deref(),
            },
        )?;
        Ok(json_created(&station_wire(station)))
    })
}

/// `GET /api/v1/radio/stations/{id}`.
pub(crate) fn get(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let radio = radio(ctx)?;
        let id = path_param(req, "id")?;
        Ok(json_ok(&station_wire(radio.get(ctx, id)?)))
    })
}

/// `PUT /api/v1/radio/stations/{id}`.
pub(crate) fn update(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let radio = radio(ctx)?;
        let id = path_param(req, "id")?;
        let body: StationRequest = parse_json_body(req)?;
        let station = radio.update(
            ctx,
            id,
            &StationUpdate {
                name: Some(&body.name),
                stream_url: Some(&body.stream_url),
                homepage_url: Some(body.homepage_url.as_deref()),
            },
        )?;
        Ok(json_ok(&station_wire(station)))
    })
}

/// `DELETE /api/v1/radio/stations/{id}`.
pub(crate) fn delete(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let radio = radio(ctx)?;
        let id = path_param(req, "id")?;
        radio.delete(ctx, id)?;
        Ok(no_content())
    })
}

/// `GET /api/v1/radio/stations/{id}/now-playing`.
pub(crate) fn now_playing(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let radio = radio(ctx)?;
        let id = path_param(req, "id")?;
        Ok(json_ok(&now_playing_wire(radio.now_playing(ctx, id)?)))
    })
}

/// `GET /api/v1/radio/stations/{id}/stream`: the station's audio with its
/// in-band metadata removed. The stream is live, so it carries no length and
/// answers no ranges.
pub(crate) fn stream(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let radio = match radio(&ctx) {
            Ok(radio) => radio,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let id = match path_param(&req, "id") {
            Ok(id) => id.to_owned(),
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        match radio.listen(&ctx, &id).await {
            Ok(stream) => Ok(Response::new(200)
                .with_header("content-type", stream.content_type.as_bytes())
                .with_header("cache-control", b"no-store")
                .with_header("accept-ranges", b"none")
                .with_header("x-content-type-options", b"nosniff")
                .with_body(Body::Stream(stream.body))),
            Err(failure) => Ok(from_failure(&ctx, &*failure)),
        }
    })
}
