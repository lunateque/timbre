//! The mirror module's log events.

use timbre_kernel::LogEvent;

/// The background job that schedules mirror passes.
pub const RUN: LogEvent = LogEvent::new("mirror.run");
/// The job starts with the given settings; fields `users` (`all` or the
/// count listed), `max_tracks`, `max_playlists`, `max_playlist_tracks`,
/// `interval_minutes`.
pub const STARTED: LogEvent = LogEvent::new("mirror.started");
/// One scheduling round failed before any pass ran; field `code`.
pub const ROUND_FAILED: LogEvent = LogEvent::new("mirror.round_failed");
/// A pass over one user's provider library began; fields `user`, `provider`.
pub const PASS_STARTED: LogEvent = LogEvent::new("mirror.pass_started");
/// A pass ended; fields `user`, `provider`, `liked`, `starred`,
/// `unstarred`, `playlists`, `playlists_removed`, `elapsed_ms`.
pub const PASS_FINISHED: LogEvent = LogEvent::new("mirror.pass_finished");
/// A pass failed; fields `user`, `provider`, `code`, `failures` in a row
/// and `retry_secs` until the next attempt.
pub const PASS_FAILED: LogEvent = LogEvent::new("mirror.pass_failed");
/// Mirrored stars and playlists were removed after the account was
/// unlinked; fields `user`, `provider`, `unstarred`, `playlists_removed`.
pub const UNLINKED_CLEARED: LogEvent = LogEvent::new("mirror.unlinked_cleared");
/// Cleaning up after an unlink failed; fields `user`, `provider`, `code`.
pub const UNLINKED_CLEAR_FAILED: LogEvent = LogEvent::new("mirror.unlinked_clear_failed");
