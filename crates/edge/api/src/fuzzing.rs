//! Wire parser entry points exposed under the `fuzzing` feature.

pub use crate::auth::extract_credential;
pub use crate::envelope::{is_json_content_type, parse_json_body, parse_optional_json_body};
