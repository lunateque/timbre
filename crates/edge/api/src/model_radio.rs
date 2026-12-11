//! Internet radio wire DTOs for `/api/v1/radio`, with their kernel conversions.

use crate::time::to_unix_ms;
use serde::{Deserialize, Serialize};
use timbre_kernel::radio::{NowPlaying, Station};

/// One radio station.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StationWire {
    /// Opaque station id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Upstream stream or playlist URL.
    pub stream_url: String,
    /// Optional homepage URL.
    pub homepage_url: Option<String>,
    /// Canonical name of the user who created the station.
    pub created_by: String,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: u64,
    /// Last change timestamp in Unix milliseconds.
    pub updated_at_ms: u64,
}

/// What a station is playing (`GET /api/v1/radio/stations/{id}/now-playing`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StationNowPlayingWire {
    /// Station id.
    pub station: String,
    /// Last title the upstream announced, if any.
    pub title: Option<String>,
    /// Whether the shared upstream is connected.
    pub live: bool,
    /// Listeners attached to the shared upstream.
    pub listeners: u32,
}

/// Request body for `POST /api/v1/radio/stations` and
/// `PUT /api/v1/radio/stations/{id}`; `PUT` replaces every field, so an
/// absent `homepage_url` clears it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationRequest {
    /// Display name.
    pub name: String,
    /// Upstream stream or playlist URL.
    pub stream_url: String,
    /// Optional homepage URL.
    #[serde(default)]
    pub homepage_url: Option<String>,
}

/// Convert a kernel [`Station`] to [`StationWire`].
#[must_use]
pub fn station_wire(station: Station) -> StationWire {
    StationWire {
        id: station.id,
        name: station.name,
        stream_url: station.stream_url,
        homepage_url: station.homepage_url,
        created_by: station.created_by,
        created_at_ms: to_unix_ms(station.created_at),
        updated_at_ms: to_unix_ms(station.updated_at),
    }
}

/// Convert a kernel [`NowPlaying`] to [`StationNowPlayingWire`].
#[must_use]
pub fn now_playing_wire(now: NowPlaying) -> StationNowPlayingWire {
    StationNowPlayingWire {
        station: now.station,
        title: now.title,
        live: now.live,
        listeners: now.listeners,
    }
}
