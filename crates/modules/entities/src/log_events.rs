//! Structured log events emitted by the `entities` module.

use timbre_kernel::LogEvent;

/// Periodic transient entity sweep job lifecycle event.
pub const SWEEP: LogEvent = LogEvent::new("entities.sweep");
/// One sweep pass completed across users.
pub const SWEEP_COMPLETED: LogEvent = LogEvent::new("entities.sweep_completed");
/// Per-user provider snapshots purged after `ProviderUnlinked`.
pub const PROVIDER_PURGED: LogEvent = LogEvent::new("entities.provider_purged");
/// All entity rows for a removed user purged after `UserRemoved`.
pub const USER_PURGED: LogEvent = LogEvent::new("entities.user_purged");
