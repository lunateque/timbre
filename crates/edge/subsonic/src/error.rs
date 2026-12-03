//! Subsonic wire error codes and kernel-failure translation.

use timbre_kernel::Failure;

/// Generic error (unsupported method, unavailable port, overloaded, etc.).
pub const GENERIC: u16 = 0;
/// Required parameter is missing or malformed.
pub const MISSING_PARAM: u16 = 10;
/// Wrong username or password (including legacy MD5 token mismatch).
pub const WRONG_CREDENTIALS: u16 = 40;
/// Token authentication (`t`+`s`) is not supported by this server.
pub const TOKEN_NOT_SUPPORTED: u16 = 41;
/// Provided authentication mechanism is not supported by this server.
pub const AUTH_NOT_SUPPORTED: u16 = 42;
/// Multiple conflicting authentication mechanisms were provided.
pub const CONFLICTING_AUTH: u16 = 43;
/// Presented API key is invalid, unknown, revoked or expired.
pub const INVALID_API_KEY: u16 = 44;
/// Authenticated user is not authorized for the requested operation.
pub const FORBIDDEN: u16 = 50;
/// Requested item was not found.
pub const NOT_FOUND: u16 = 70;

/// Standard message for missing required ports (`specs/phase-1.md`).
pub const NOT_AVAILABLE_MESSAGE: &str = "not available on this server";

/// Standard message for unimplemented Subsonic endpoints (`specs/phase-1.md`).
pub const NOT_SUPPORTED_MESSAGE: &str = "not supported";

/// Translate a kernel or domain [`Failure`] into a `(code, message)` pair for
/// the Subsonic `<error>` payload without leaking internal details.
#[must_use]
pub fn from_failure(failure: &dyn Failure) -> (u16, String) {
    let code = failure.code().as_str();
    if matches!(
        code,
        "folders.not_available" | "stream.catalog_unavailable" | "library.not_configured"
    ) {
        return (GENERIC, NOT_AVAILABLE_MESSAGE.to_owned());
    }
    if code.ends_with(".not_found") || failure.status() == 404 {
        return (NOT_FOUND, "Requested data was not found.".to_owned());
    }
    if code.ends_with(".forbidden") || failure.status() == 403 {
        return (
            FORBIDDEN,
            "User is not authorized for the given operation.".to_owned(),
        );
    }
    if code.ends_with(".invalid_input") || failure.status() == 400 {
        return (MISSING_PARAM, failure.public_message().to_owned());
    }
    if code == "stream.overloaded" || failure.status() == 503 {
        return (
            GENERIC,
            "Server is busy, please try again later.".to_owned(),
        );
    }
    (GENERIC, failure.public_message().to_owned())
}
