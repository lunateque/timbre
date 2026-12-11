//! The radio module's failures.

use timbre_kernel::{Failure, FailureCode};

/// The module was used before its configuration ran or without a database.
pub const NOT_CONFIGURED: FailureCode = FailureCode::new("radio.not_configured");
/// A `[radio]` setting is out of range.
pub const INVALID_CONFIG: FailureCode = FailureCode::new("radio.invalid_config");
/// A station name or URL is malformed.
pub const INVALID_INPUT: FailureCode = FailureCode::new("radio.invalid_input");
/// No station has the given id.
pub const NOT_FOUND: FailureCode = FailureCode::new("radio.not_found");
/// The caller does not hold `radio.manage`.
pub const FORBIDDEN: FailureCode = FailureCode::new("radio.forbidden");
/// The configured number of stored stations is reached.
pub const LIMIT_REACHED: FailureCode = FailureCode::new("radio.limit_reached");
/// The configured number of simultaneously playing stations is reached.
pub const TOO_MANY_STATIONS: FailureCode = FailureCode::new("radio.too_many_stations");
/// A per-station or server-wide listener limit is reached.
pub const TOO_MANY_LISTENERS: FailureCode = FailureCode::new("radio.too_many_listeners");
/// The upstream could not be reached or answered with an error.
pub const UPSTREAM_FAILED: FailureCode = FailureCode::new("radio.upstream_failed");
/// The upstream is an HLS playlist, which the shared relay does not carry.
pub const UNSUPPORTED_STREAM: FailureCode = FailureCode::new("radio.unsupported_stream");
/// A station playlist held no usable stream URL, nested too deep or was too large.
pub const PLAYLIST_INVALID: FailureCode = FailureCode::new("radio.playlist_invalid");
/// The listener fell further behind the live stream than its buffer allows.
pub const LISTENER_LAGGED: FailureCode = FailureCode::new("radio.listener_lagged");
/// A stored station row could not be read.
pub const STORED_INVALID: FailureCode = FailureCode::new("radio.stored_invalid");

/// Errors produced by the `radio` module.
#[derive(Clone, Debug)]
pub enum RadioFailure {
    /// See [`NOT_CONFIGURED`].
    NotConfigured,
    /// See [`INVALID_CONFIG`].
    InvalidConfig(&'static str),
    /// See [`INVALID_INPUT`].
    InvalidInput(&'static str),
    /// See [`NOT_FOUND`].
    NotFound,
    /// See [`FORBIDDEN`].
    Forbidden,
    /// See [`LIMIT_REACHED`].
    LimitReached,
    /// See [`TOO_MANY_STATIONS`].
    TooManyStations,
    /// See [`TOO_MANY_LISTENERS`]; the scope is `station` or `server`.
    TooManyListeners(&'static str),
    /// See [`UPSTREAM_FAILED`]; carries the underlying code or status.
    UpstreamFailed(String),
    /// See [`UNSUPPORTED_STREAM`].
    UnsupportedStream,
    /// See [`PLAYLIST_INVALID`].
    PlaylistInvalid(&'static str),
    /// See [`LISTENER_LAGGED`].
    ListenerLagged,
    /// See [`STORED_INVALID`].
    StoredInvalid(String),
}

impl RadioFailure {
    /// Box this failure for `Fallible` returns.
    pub(crate) fn boxed(self) -> Box<dyn Failure> {
        Box::new(self)
    }
}

impl Failure for RadioFailure {
    fn code(&self) -> FailureCode {
        match self {
            Self::NotConfigured => NOT_CONFIGURED,
            Self::InvalidConfig(_) => INVALID_CONFIG,
            Self::InvalidInput(_) => INVALID_INPUT,
            Self::NotFound => NOT_FOUND,
            Self::Forbidden => FORBIDDEN,
            Self::LimitReached => LIMIT_REACHED,
            Self::TooManyStations => TOO_MANY_STATIONS,
            Self::TooManyListeners(_) => TOO_MANY_LISTENERS,
            Self::UpstreamFailed(_) => UPSTREAM_FAILED,
            Self::UnsupportedStream => UNSUPPORTED_STREAM,
            Self::PlaylistInvalid(_) => PLAYLIST_INVALID,
            Self::ListenerLagged => LISTENER_LAGGED,
            Self::StoredInvalid(_) => STORED_INVALID,
        }
    }

    fn status(&self) -> u16 {
        match self {
            Self::InvalidInput(_) => 400,
            Self::Forbidden => 403,
            Self::NotFound => 404,
            Self::LimitReached => 422,
            Self::InvalidConfig(_) | Self::StoredInvalid(_) => 500,
            Self::UpstreamFailed(_) | Self::UnsupportedStream | Self::PlaylistInvalid(_) => 502,
            Self::NotConfigured
            | Self::TooManyStations
            | Self::TooManyListeners(_)
            | Self::ListenerLagged => 503,
        }
    }

    fn public_message(&self) -> &str {
        match self {
            Self::NotConfigured => "Internet radio is not configured.",
            Self::InvalidConfig(reason)
            | Self::InvalidInput(reason)
            | Self::PlaylistInvalid(reason) => reason,
            Self::NotFound => "The requested radio station was not found.",
            Self::Forbidden => "Only administrators may change radio stations.",
            Self::LimitReached => "The maximum number of radio stations is reached.",
            Self::TooManyStations => {
                "Too many radio stations are playing right now; try again later."
            }
            Self::TooManyListeners("station") => {
                "This radio station has the maximum number of listeners; try again later."
            }
            Self::TooManyListeners(_) => {
                "The server has the maximum number of radio listeners; try again later."
            }
            Self::UpstreamFailed(_) => "The radio station could not be reached.",
            Self::UnsupportedStream => {
                "This radio station uses a stream format that is not supported."
            }
            Self::ListenerLagged => "The connection fell too far behind the live stream.",
            Self::StoredInvalid(_) => "A stored radio station could not be read.",
        }
    }
}
