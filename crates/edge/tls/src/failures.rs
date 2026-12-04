//! Failure codes and typed failures for `timbre-edge-tls`.

use timbre_kernel::{Failure, FailureCode};

/// `[tls]` configuration failed validation.
pub const INVALID_CONFIG: FailureCode = FailureCode::new("tls.invalid_config");
/// Requested TLS crypto provider or ACME feature is unavailable on this build or CPU.
pub const PROVIDER_UNAVAILABLE: FailureCode = FailureCode::new("tls.provider_unavailable");
/// Certificate PEM/DER data is missing, malformed or mismatched with its private key.
pub const CERT_INVALID: FailureCode = FailureCode::new("tls.cert_invalid");
/// Private key file is missing, symlinked, unreadable or malformed.
pub const KEY_INVALID: FailureCode = FailureCode::new("tls.key_invalid");
/// Filesystem or listener I/O error inside the TLS edge.
pub const IO_FAILED: FailureCode = FailureCode::new("tls.io_failed");
/// ACME account, order, challenge or certificate download failed.
pub const ACME_FAILED: FailureCode = FailureCode::new("tls.acme_failed");

/// Failures raised while configuring, starting or maintaining HTTPS.
#[derive(Debug)]
pub enum TlsFailure {
    /// `[tls]` configuration is malformed or contradictory.
    InvalidConfig {
        /// Human-readable reason naming the offending setting.
        reason: String,
    },
    /// Requested provider or ACME capability is not available.
    ProviderUnavailable {
        /// Human-readable explanation.
        reason: String,
    },
    /// Certificate chain failed parsing, validity check or key match.
    CertInvalid {
        /// Human-readable explanation.
        reason: String,
    },
    /// Private key file failed safety checks or decoding.
    KeyInvalid {
        /// Human-readable explanation.
        reason: String,
    },
    /// Local filesystem or socket bind error.
    IoFailed {
        /// Human-readable explanation.
        reason: String,
    },
    /// ACME client protocol or CA error.
    AcmeFailed {
        /// Human-readable explanation.
        reason: String,
    },
}

impl TlsFailure {
    /// Wrap this failure into a boxed kernel [`Failure`].
    #[must_use]
    pub(crate) fn boxed(self) -> Box<dyn Failure> {
        Box::new(self)
    }
}

impl Failure for TlsFailure {
    fn code(&self) -> FailureCode {
        match self {
            Self::InvalidConfig { .. } => INVALID_CONFIG,
            Self::ProviderUnavailable { .. } => PROVIDER_UNAVAILABLE,
            Self::CertInvalid { .. } => CERT_INVALID,
            Self::KeyInvalid { .. } => KEY_INVALID,
            Self::IoFailed { .. } => IO_FAILED,
            Self::AcmeFailed { .. } => ACME_FAILED,
        }
    }

    fn status(&self) -> u16 {
        500
    }

    fn public_message(&self) -> &str {
        match self {
            Self::InvalidConfig { .. } => "The TLS configuration is invalid.",
            Self::ProviderUnavailable { .. } => {
                "The requested TLS crypto provider is not available on this host."
            }
            Self::CertInvalid { .. } => "The TLS certificate could not be loaded.",
            Self::KeyInvalid { .. } => "The TLS private key could not be loaded.",
            Self::IoFailed { .. } => "A TLS storage or listener operation failed.",
            Self::AcmeFailed { .. } => "Automatic TLS certificate issuance failed.",
        }
    }
}
