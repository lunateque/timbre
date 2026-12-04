//! Log events emitted by the `subsonic` module.

use timbre_kernel::LogEvent;

/// Startup summary of registered OpenSubsonic routes and configuration.
pub const STARTED: LogEvent = LogEvent::new("subsonic.started");
/// A client sent a malformed, expired, or forged `transcodeParams` token.
pub const TRANSCODE_TOKEN_REJECTED: LogEvent = LogEvent::new("subsonic.transcode_token_rejected");
/// An authenticated user attempted an admin-only Subsonic operation (`getUser`/`getUsers`).
pub const ACCESS_DENIED: LogEvent = LogEvent::new("subsonic.access_denied");
/// The stream profile of the caller's device could not be read; the server
/// default was used for the request.
pub const DEVICE_PROFILE_UNREADABLE: LogEvent = LogEvent::new("subsonic.device_profile_unreadable");
