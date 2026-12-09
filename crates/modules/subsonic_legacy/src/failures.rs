//! Failure codes and typed errors for the `subsonic_legacy` module.

use timbre_kernel::{Failure, FailureCode};

/// A `[subsonic_legacy]` configuration setting is invalid.
pub const INVALID_CONFIG: FailureCode = FailureCode::new("subsonic_legacy.invalid_config");
/// The key file is a symlink, not a regular file, wrong owner, or invalid key.
pub const KEY_INVALID: FailureCode = FailureCode::new("subsonic_legacy.key_invalid");
/// The key file or its parent directory could not be read or created.
pub const KEY_IO: FailureCode = FailureCode::new("subsonic_legacy.key_io");
/// The host installed no shared database resource or skipped config validation.
pub const NOT_CONFIGURED: FailureCode = FailureCode::new("subsonic_legacy.not_configured");
/// A rendered XML 1.0 response exceeded the configured output byte ceiling.
pub const RESPONSE_TOO_LARGE: FailureCode = FailureCode::new("subsonic_legacy.response_too_large");
/// Storing another device secret would exceed the per-user legacy verification cap.
pub const DEVICE_LIMIT_REACHED: FailureCode =
    FailureCode::new("subsonic_legacy.device_limit_reached");

/// Errors produced by the `subsonic_legacy` module.
#[derive(Debug)]
pub enum LegacyFailure {
    /// A setting under `[subsonic_legacy]` failed validation.
    InvalidConfig(&'static str),
    /// The configured key file is malformed, wrong owner, a symlink, or not a regular file.
    KeyInvalid,
    /// Reading, creating, or writing the key file failed with an I/O error.
    KeyIo {
        /// Diagnostic description for logs only; never returned to clients.
        reason: String,
    },
    /// The shared database resource or startup configuration is absent.
    NotConfigured,
    /// Rendered XML exceeded the maximum allowed response byte budget.
    ResponseTooLarge,
    /// Storing another legacy secret copy would exceed `MAX_USER_DEVICES`.
    DeviceLimitReached,
}

impl LegacyFailure {
    /// Box this failure for `Fallible` returns.
    pub(crate) fn boxed(self) -> Box<dyn Failure> {
        Box::new(self)
    }
}

impl Failure for LegacyFailure {
    fn code(&self) -> FailureCode {
        match self {
            Self::InvalidConfig(_) => INVALID_CONFIG,
            Self::KeyInvalid => KEY_INVALID,
            Self::KeyIo { .. } => KEY_IO,
            Self::NotConfigured => NOT_CONFIGURED,
            Self::ResponseTooLarge => RESPONSE_TOO_LARGE,
            Self::DeviceLimitReached => DEVICE_LIMIT_REACHED,
        }
    }

    fn status(&self) -> u16 {
        match self {
            Self::InvalidConfig(_)
            | Self::KeyInvalid
            | Self::KeyIo { .. }
            | Self::ResponseTooLarge => 500,
            Self::NotConfigured => 503,
            Self::DeviceLimitReached => 409,
        }
    }

    fn public_message(&self) -> &str {
        match self {
            Self::InvalidConfig(reason) => reason,
            Self::KeyInvalid => "The legacy Subsonic key file is invalid.",
            Self::KeyIo { .. } => "The legacy Subsonic key file could not be accessed.",
            Self::NotConfigured => "Legacy Subsonic storage is not configured.",
            Self::ResponseTooLarge => "The XML response exceeded the maximum allowed size.",
            Self::DeviceLimitReached => {
                "This user has reached the maximum number of legacy Subsonic devices."
            }
        }
    }
}
