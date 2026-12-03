//! Fuzzing entry points for Subsonic wire parsers.

pub use crate::auth::{decode_enc_password, extract_credential};
pub use crate::client_info::{parse_client_info, to_capabilities};
pub use crate::format::{WireFormat, parse_format_param};
pub use crate::params::parse_bool;
