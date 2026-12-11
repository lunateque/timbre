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
/// A non-empty `search3` searched the caller's providers: how many were
/// asked, answered in time or ran late, the remote songs returned and the
/// time spent.
pub const LIVE_SEARCH: LogEvent = LogEvent::new("subsonic.live_search");
/// A provider already had its cap of unfinished live searches; it was
/// left out of this request.
pub const LIVE_SEARCH_SKIPPED: LogEvent = LogEvent::new("subsonic.live_search_skipped");
/// One provider's live search failed; the request went on without it.
pub const LIVE_SEARCH_PROVIDER_FAILED: LogEvent =
    LogEvent::new("subsonic.live_search_provider_failed");
