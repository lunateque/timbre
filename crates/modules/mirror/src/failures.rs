//! The mirror module's failures.

use timbre_kernel::{Failure, FailureCode};

/// The module was used before its configuration ran or without a database.
pub const NOT_CONFIGURED: FailureCode = FailureCode::new("mirror.not_configured");
/// A `[mirror]` setting is out of range.
pub const INVALID_CONFIG: FailureCode = FailureCode::new("mirror.invalid_config");
/// A port a mirror pass writes through is not registered.
pub const UNAVAILABLE: FailureCode = FailureCode::new("mirror.unavailable");

/// Errors produced by the `mirror` module.
#[derive(Clone, Debug)]
pub enum MirrorFailure {
    /// See [`NOT_CONFIGURED`].
    NotConfigured,
    /// See [`INVALID_CONFIG`].
    InvalidConfig(&'static str),
    /// See [`UNAVAILABLE`]; names the missing service.
    Unavailable(&'static str),
}

impl MirrorFailure {
    /// Box this failure for kernel return types.
    #[must_use]
    pub fn boxed(self) -> Box<dyn Failure> {
        Box::new(self)
    }
}

impl Failure for MirrorFailure {
    fn code(&self) -> FailureCode {
        match self {
            Self::NotConfigured => NOT_CONFIGURED,
            Self::InvalidConfig(_) => INVALID_CONFIG,
            Self::Unavailable(_) => UNAVAILABLE,
        }
    }

    fn status(&self) -> u16 {
        match self {
            Self::NotConfigured | Self::Unavailable(_) => 503,
            Self::InvalidConfig(_) => 500,
        }
    }

    fn public_message(&self) -> &str {
        match self {
            Self::NotConfigured => "The mirror module is not configured.",
            Self::InvalidConfig(message) | Self::Unavailable(message) => message,
        }
    }
}
