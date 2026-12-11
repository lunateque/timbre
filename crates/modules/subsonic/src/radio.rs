//! Internet radio OpenSubsonic endpoints (`getInternetRadioStations`,
//! `createInternetRadioStation`, `updateInternetRadioStation`,
//! `deleteInternetRadioStation`).

use crate::support::{SubsonicError, blocking_payload};
use std::sync::Arc;
use timbre_edge_subsonic::model::{InternetRadioStationWire, InternetRadioStationsWire, Payload};
use timbre_edge_subsonic::params;
use timbre_kernel::http::{Request, Response};
use timbre_kernel::radio::{NewStation, Radio, Station, StationUpdate};
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest};

/// Pages read for one `getInternetRadioStations`; the module caps stored
/// stations well below this many pages.
const MAX_STATION_PAGES: usize = 40;

fn radio(ctx: &Ctx) -> Result<Arc<dyn Radio>, SubsonicError> {
    ctx.ports()
        .get::<dyn Radio>()
        .ok_or_else(SubsonicError::unavailable)
}

fn wire(station: Station) -> InternetRadioStationWire {
    InternetRadioStationWire {
        id: station.id,
        name: station.name,
        stream_url: station.stream_url,
        home_page_url: station.homepage_url,
    }
}

fn required<'a>(
    req: &'a Request,
    key: &str,
    message: &'static str,
) -> Result<&'a str, SubsonicError> {
    params::required_str(req, key).ok_or_else(|| SubsonicError::missing(message))
}

pub(crate) fn get_internet_radio_stations(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let radio = radio(ctx)?;
        let mut stations = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_STATION_PAGES {
            let page = radio.list(
                ctx,
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            )?;
            stations.extend(page.items.into_iter().map(wire));
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        Ok(Payload::InternetRadioStations(InternetRadioStationsWire {
            internet_radio_station: stations,
        }))
    })
}

pub(crate) fn create_internet_radio_station(
    ctx: Ctx,
    req: Request,
) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let radio = radio(ctx)?;
        let stream_url = required(
            req,
            "streamUrl",
            "Required parameter `streamUrl` is missing.",
        )?;
        let name = required(req, "name", "Required parameter `name` is missing.")?;
        radio.create(
            ctx,
            &NewStation {
                name,
                stream_url,
                homepage_url: params::opt_str(req, "homepageUrl"),
            },
        )?;
        Ok(Payload::Empty)
    })
}

pub(crate) fn update_internet_radio_station(
    ctx: Ctx,
    req: Request,
) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let radio = radio(ctx)?;
        let id = required(req, "id", "Required parameter `id` is missing.")?;
        let stream_url = required(
            req,
            "streamUrl",
            "Required parameter `streamUrl` is missing.",
        )?;
        let name = required(req, "name", "Required parameter `name` is missing.")?;
        radio.update(
            ctx,
            id,
            &StationUpdate {
                name: Some(name),
                stream_url: Some(stream_url),
                homepage_url: Some(params::opt_str(req, "homepageUrl")),
            },
        )?;
        Ok(Payload::Empty)
    })
}

pub(crate) fn delete_internet_radio_station(
    ctx: Ctx,
    req: Request,
) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let radio = radio(ctx)?;
        let id = required(req, "id", "Required parameter `id` is missing.")?;
        radio.delete(ctx, id)?;
        Ok(Payload::Empty)
    })
}
