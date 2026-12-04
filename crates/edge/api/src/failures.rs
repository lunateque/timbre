//! Wire-level `api.*` failure codes and validation errors.

use timbre_kernel::{Failure, FailureCode};

/// Request lacked valid authentication or credentials were rejected.
pub const UNAUTHORIZED: FailureCode = FailureCode::new("api.unauthorized");
/// Request supplied conflicting authentication headers or values.
pub const AUTH_CONFLICT: FailureCode = FailureCode::new("api.auth_conflict");
/// No registered credential provider handles the presented credential kind.
pub const AUTH_UNSUPPORTED: FailureCode = FailureCode::new("api.auth_unsupported");
/// Authentication throttle refused the request.
pub const THROTTLED: FailureCode = FailureCode::new("api.throttled");
/// Authenticated principal lacks the required permission.
pub const FORBIDDEN: FailureCode = FailureCode::new("api.forbidden");
/// Request JSON body is missing, malformed, or carries unknown fields.
pub const INVALID_JSON: FailureCode = FailureCode::new("api.invalid_json");
/// A path or query parameter is missing, malformed, or out of range.
pub const INVALID_PARAM: FailureCode = FailureCode::new("api.invalid_param");
/// Request carried a non-empty body without `Content-Type: application/json`.
pub const UNSUPPORTED_MEDIA_TYPE: FailureCode = FailureCode::new("api.unsupported_media_type");
/// Response payload failed to serialize to JSON.
pub const SERIALIZATION_FAILED: FailureCode = FailureCode::new("api.serialization_failed");

/// Validation error produced while parsing an inbound `/api/v1` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireError {
    status: u16,
    code: FailureCode,
    message: &'static str,
}

impl WireError {
    /// Construct a wire validation error.
    #[must_use]
    pub const fn new(status: u16, code: FailureCode, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
        }
    }

    /// `400 api.invalid_json`.
    #[must_use]
    pub const fn invalid_json(message: &'static str) -> Self {
        Self::new(400, INVALID_JSON, message)
    }

    /// `400 api.invalid_param`.
    #[must_use]
    pub const fn invalid_param(message: &'static str) -> Self {
        Self::new(400, INVALID_PARAM, message)
    }

    /// `415 api.unsupported_media_type`.
    #[must_use]
    pub const fn unsupported_media_type() -> Self {
        Self::new(
            415,
            UNSUPPORTED_MEDIA_TYPE,
            "Request body requires `Content-Type: application/json`.",
        )
    }
}

impl Failure for WireError {
    fn code(&self) -> FailureCode {
        self.code
    }

    fn status(&self) -> u16 {
        self.status
    }

    fn public_message(&self) -> &str {
        self.message
    }
}
