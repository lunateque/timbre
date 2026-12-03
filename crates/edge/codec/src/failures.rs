//! Failure codes returned by the codec edge.

use timbre_kernel::{Failure, FailureCode};

/// Reading the audio file failed with an I/O error.
pub const IO: FailureCode = FailureCode::new("codec.io");
/// The input container, audio codec, or requested parameters are not supported.
pub const UNSUPPORTED: FailureCode = FailureCode::new("codec.unsupported");
/// The input media is malformed, corrupt, or exceeds safety bounds.
pub const INVALID: FailureCode = FailureCode::new("codec.invalid");
/// Seeking to the requested time offset is not supported for this input.
pub const UNSEEKABLE: FailureCode = FailureCode::new("codec.unseekable");
/// Encoding audio output failed.
pub const ENCODE: FailureCode = FailureCode::new("codec.encode");

#[derive(Debug)]
pub(crate) enum CodecFailure {
    Io(std::io::Error),
    Unsupported(String),
    Invalid(String),
    Unseekable(String),
    Encode(String),
}

impl Failure for CodecFailure {
    fn code(&self) -> FailureCode {
        match self {
            Self::Io(_) => IO,
            Self::Unsupported(_) => UNSUPPORTED,
            Self::Invalid(_) => INVALID,
            Self::Unseekable(_) => UNSEEKABLE,
            Self::Encode(_) => ENCODE,
        }
    }

    fn status(&self) -> u16 {
        match self {
            Self::Io(_) | Self::Encode(_) => 500,
            Self::Unsupported(_) => 415,
            Self::Invalid(_) | Self::Unseekable(_) => 422,
        }
    }

    fn public_message(&self) -> &str {
        match self {
            Self::Io(error) => {
                let _ = error.kind();
                "The audio file could not be read."
            }
            Self::Unsupported(detail) => {
                let _ = detail.len();
                "The audio format is not supported for transcoding."
            }
            Self::Invalid(detail) => {
                let _ = detail.len();
                "The audio file is invalid or damaged."
            }
            Self::Unseekable(detail) => {
                let _ = detail.len();
                "The requested time offset cannot be reached for this audio file."
            }
            Self::Encode(detail) => {
                let _ = detail.len();
                "Audio encoding failed."
            }
        }
    }
}

pub(crate) fn io(error: std::io::Error) -> Box<dyn Failure> {
    if matches!(
        error.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::InvalidData
    ) {
        invalid(error.to_string())
    } else {
        Box::new(CodecFailure::Io(error))
    }
}

pub(crate) fn unsupported(message: impl Into<String>) -> Box<dyn Failure> {
    Box::new(CodecFailure::Unsupported(message.into()))
}

pub(crate) fn invalid(message: impl Into<String>) -> Box<dyn Failure> {
    Box::new(CodecFailure::Invalid(message.into()))
}

pub(crate) fn unseekable(message: impl Into<String>) -> Box<dyn Failure> {
    Box::new(CodecFailure::Unseekable(message.into()))
}

pub(crate) fn encode(message: impl Into<String>) -> Box<dyn Failure> {
    Box::new(CodecFailure::Encode(message.into()))
}
