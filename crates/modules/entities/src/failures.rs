//! Failure codes and typed failures for the `entities` module.

use std::fmt;
use timbre_kernel::{Failure, FailureCode};

/// Module was invoked before configuration or database wiring completed.
pub const NOT_CONFIGURED: FailureCode = FailureCode::new("entities.not_configured");
/// Invalid `[entities]` configuration value.
pub const INVALID_CONFIG: FailureCode = FailureCode::new("entities.invalid_config");
/// Malformed cursor, limit, or entity reference input.
pub const INVALID_INPUT: FailureCode = FailureCode::new("entities.invalid_input");
/// Requested remote entity was not found upstream or in storage.
pub const NOT_FOUND: FailureCode = FailureCode::new("entities.not_found");
/// Operation is not supported in this release.
pub const NOT_SUPPORTED: FailureCode = FailureCode::new("entities.not_supported");
/// `Providers` port is absent when attempting network materialization.
pub const PROVIDERS_UNAVAILABLE: FailureCode = FailureCode::new("entities.providers_unavailable");
/// Internal SQLite or serialization error inside `entities`.
pub const INTERNAL: FailureCode = FailureCode::new("entities.internal");

/// Typed failures raised by `timbre-entities`.
#[derive(Debug)]
pub enum EntitiesFailure {
    /// Required resource (`SharedDatabase` or module state) is missing.
    NotConfigured,
    /// Invalid `[entities]` config value.
    InvalidConfig(&'static str),
    /// Invalid request parameter, reference, or sync cursor.
    InvalidInput(&'static str),
    /// Remote entity not found.
    NotFound(&'static str),
    /// Unsupported operation.
    NotSupported(&'static str),
    /// `Providers` port is not registered.
    ProvidersUnavailable,
    /// Unexpected storage or internal error.
    Internal(String),
}

impl EntitiesFailure {
    /// Box this failure into a trait object for `Fallible<T>`.
    pub fn boxed(self) -> Box<dyn Failure> {
        Box::new(self)
    }
}

impl fmt::Display for EntitiesFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfigured => f.write_str("entities module is not configured"),
            Self::InvalidConfig(msg)
            | Self::InvalidInput(msg)
            | Self::NotFound(msg)
            | Self::NotSupported(msg) => f.write_str(msg),
            Self::ProvidersUnavailable => f.write_str("providers service is not available"),
            Self::Internal(reason) => write!(f, "entities internal error: {reason}"),
        }
    }
}

impl Failure for EntitiesFailure {
    fn code(&self) -> FailureCode {
        match self {
            Self::NotConfigured => NOT_CONFIGURED,
            Self::InvalidConfig(_) => INVALID_CONFIG,
            Self::InvalidInput(_) => INVALID_INPUT,
            Self::NotFound(_) => NOT_FOUND,
            Self::NotSupported(_) => NOT_SUPPORTED,
            Self::ProvidersUnavailable => PROVIDERS_UNAVAILABLE,
            Self::Internal(_) => INTERNAL,
        }
    }

    fn status(&self) -> u16 {
        match self {
            Self::NotConfigured | Self::Internal(_) => 500,
            Self::InvalidConfig(_) | Self::InvalidInput(_) => 400,
            Self::NotFound(_) => 404,
            Self::NotSupported(_) | Self::ProvidersUnavailable => 501,
        }
    }

    fn public_message(&self) -> &str {
        match self {
            Self::NotConfigured => "Entity service is not configured.",
            Self::InvalidConfig(msg)
            | Self::InvalidInput(msg)
            | Self::NotFound(msg)
            | Self::NotSupported(msg) => msg,
            Self::ProvidersUnavailable => "External providers service is not available.",
            Self::Internal(_) => "Entity storage failed unexpectedly.",
        }
    }
}
