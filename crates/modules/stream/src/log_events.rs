//! Typed log events emitted by the stream module.

use timbre_kernel::LogEvent;

/// Emitted once per direct or transcoded audio request when the stream finishes,
/// errors, or drops.
pub const AUDIO_SERVED: LogEvent = LogEvent::new("stream.audio_served");

/// Emitted when an input container header disagreed with its decoded sample count
/// and the exact-length transcode backstop padded or closed cleanly at the budget.
pub const LENGTH_MISMATCH: LogEvent = LogEvent::new("stream.length_mismatch");

/// Emitted when a global or per-user concurrency permit cap refuses a stream or
/// transcode request (`503 stream.overloaded`).
pub const OVERLOADED: LogEvent = LogEvent::new("stream.overloaded");
