//! Structured log events emitted by the `subsonic_legacy` module.

use timbre_kernel::LogEvent;

/// A new AEAD key file was generated and written on first use.
pub const KEY_CREATED: LogEvent = LogEvent::new("subsonic_legacy.key_created");
/// An existing key file has group or world permission bits set on Unix.
pub const KEY_FILE_PERMISSIVE: LogEvent = LogEvent::new("subsonic_legacy.key_file_permissive");
/// The key file's parent directory is group or world writable on Unix.
pub const KEY_DIR_PERMISSIVE: LogEvent = LogEvent::new("subsonic_legacy.key_dir_permissive");
/// An encrypted copy of a device secret was stored or updated.
pub const SECRET_STORED: LogEvent = LogEvent::new("subsonic_legacy.secret_stored");
/// A stored encrypted device secret was deleted after revocation.
pub const SECRET_REMOVED: LogEvent = LogEvent::new("subsonic_legacy.secret_removed");
/// All stored encrypted secrets for a removed or newly added user were purged.
pub const USER_CLEARED: LogEvent = LogEvent::new("subsonic_legacy.user_cleared");
/// A stored secret row could not be decrypted with the current key.
pub const COPY_UNDECRYPTABLE: LogEvent = LogEvent::new("subsonic_legacy.copy_undecryptable");
/// A user has more stored devices than the legacy verification window checks.
pub const DEVICE_CAP_REACHED: LogEvent = LogEvent::new("subsonic_legacy.device_cap_reached");
/// Legacy credential verification failed due to storage or key unavailability.
pub const VERIFICATION_FAILED: LogEvent = LogEvent::new("subsonic_legacy.verification_failed");
/// A legacy Subsonic HTTP handler encountered an internal error.
pub const ROUTE_FAILED: LogEvent = LogEvent::new("subsonic_legacy.route_failed");
