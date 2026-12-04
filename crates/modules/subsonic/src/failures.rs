//! Failures emitted by the `subsonic` module.

use timbre_kernel::{Failure, FailureCode};

/// The module was invoked before startup configuration completed.
pub const NOT_CONFIGURED: FailureCode = FailureCode::new("subsonic.not_configured");
/// Reading a cached media or artwork file failed.
pub const MEDIA_IO: FailureCode = FailureCode::new("subsonic.media_io");
/// A `[subsonic]` setting is out of range.
pub const INVALID_CONFIG: FailureCode = FailureCode::new("subsonic.invalid_config");

/// Failure enum for `subsonic`.
#[derive(Debug)]
pub enum SubsonicFailure {
    /// Startup configuration has not run yet.
    NotConfigured,
    /// Reading a cached media or artwork asset failed.
    MediaIo(&'static str),
    /// A `[subsonic]` setting is out of range; the message names it.
    InvalidConfig(&'static str),
}

impl SubsonicFailure {
    /// Box this failure for kernel return types.
    #[must_use]
    pub fn boxed(self) -> Box<dyn Failure> {
        Box::new(self)
    }
}

impl Failure for SubsonicFailure {
    fn code(&self) -> FailureCode {
        match self {
            Self::NotConfigured => NOT_CONFIGURED,
            Self::MediaIo(_) => MEDIA_IO,
            Self::InvalidConfig(_) => INVALID_CONFIG,
        }
    }

    fn status(&self) -> u16 {
        match self {
            Self::NotConfigured | Self::MediaIo(_) | Self::InvalidConfig(_) => 500,
        }
    }

    fn public_message(&self) -> &str {
        match self {
            Self::NotConfigured => "The subsonic module is not configured.",
            Self::MediaIo(msg) | Self::InvalidConfig(msg) => msg,
        }
    }
}
