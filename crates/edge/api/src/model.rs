//! Top-level `/api/v1` wire models: pagination, discovery, auth, and scan.

use serde::{Deserialize, Serialize};

/// Paginated collection response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PageWire<T> {
    /// Items on this page.
    pub items: Vec<T>,
    /// Zero-based offset applied to this page.
    pub offset: usize,
    /// Requested page size ceiling.
    pub limit: usize,
    /// Whether further items exist after this page.
    pub has_more: bool,
    /// Opaque continuation token for the next page, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Public server capability discovery (`GET /api/v1/capabilities`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CapabilitiesWire {
    /// Protocol version (`"v1"`).
    pub protocol: &'static str,
    /// Server package version.
    pub server_version: &'static str,
    /// Credential modes registered on this server (`"api_key"`, `"bearer"`, `"forwarded"`).
    pub auth_modes: Vec<&'static str>,
    /// Registered domain capabilities (`"catalog"`, `"stream"`, `"artwork"`, ...).
    pub modules: Vec<&'static str>,
    /// Output codecs supported for on-the-fly transcoding.
    pub transcode_codecs: Vec<&'static str>,
    /// Maximum items served per page request.
    pub max_page_limit: usize,
}

/// Authenticated principal and optional device summary (`GET /api/v1/auth/me`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MeWire {
    /// Canonical user name.
    pub user: String,
    /// Declared permissions held by this principal.
    pub permissions: Vec<String>,
    /// Authenticating device record, when the credential belongs to a device
    /// owned by this user and `Directory` is registered.
    pub device: Option<DeviceWire>,
    /// Whether `POST /api/v1/auth/logout` can revoke the calling device.
    pub can_revoke_device: bool,
}

/// Non-secret device summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeviceWire {
    /// Opaque device id.
    pub id: String,
    /// User-assigned device label.
    pub label: String,
    /// Non-secret lookup prefix of the active key.
    pub key_prefix: String,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: u64,
    /// Last use timestamp in Unix milliseconds, when recorded.
    pub last_used_at_ms: Option<u64>,
    /// Expiration timestamp in Unix milliseconds, when set.
    pub expires_at_ms: Option<u64>,
    /// Default streaming profile configured on this device.
    pub stream_profile: StreamProfileWire,
}

/// Device or server default stream profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StreamProfileWire {
    /// Maximum bitrate ceiling in kbps, when set.
    pub max_bitrate_kbps: Option<u32>,
    /// Default stream format (`"raw"`, `"opus"`, `"mp3"`, `"aac"`), when set.
    pub format: Option<String>,
}

/// Result of `POST /api/v1/auth/logout`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogoutWire {
    /// `true` when the calling device key was revoked.
    pub revoked: bool,
    /// Opaque device id that was revoked, or `null` when not a device session.
    pub device_id: Option<String>,
}

/// Empty JSON object accepted by endpoints whose body is optional.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyBody {}

/// Request body for `POST /api/v1/library/scan`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanRequest {
    /// Bypass folder hashes and re-read every audio file when `true`.
    #[serde(default)]
    pub full: bool,
}

/// Current or most recent library scan status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScanStatusWire {
    /// Whether a scan is currently running.
    pub scanning: bool,
    /// Indexed catalog tracks.
    pub tracks: u64,
    /// Folders inspected in the current or last scan.
    pub folders: u64,
    /// Files opened by the tag reader in the current or last scan.
    pub tag_reads: u64,
    /// Files that could not be read in the current or last scan.
    pub unreadable: u64,
    /// Completion timestamp of the last scan in Unix milliseconds, when known.
    pub finished_at_ms: Option<u64>,
}
