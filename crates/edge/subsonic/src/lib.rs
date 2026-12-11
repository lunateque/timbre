//! Shared OpenSubsonic wire primitives: response envelope, typed payloads,
//! JSON rendering, optional XML port contract, credential extraction, denial
//! rendering, parameter parsing and catalog/activity wire conversion.

#![warn(missing_docs)]

pub mod auth;
pub mod client_info;
pub mod convert;
pub mod convert_remote;
pub mod enrich;
pub mod error;
pub mod format;
#[cfg(feature = "fuzzing")]
pub mod fuzzing;
pub mod ids;
pub mod model;
pub mod model_lists;
pub mod model_media;
pub mod model_ops;
pub mod params;
pub mod time;

pub use serde_json;

use timbre_kernel::credential::SchemeName;
use timbre_kernel::identity::Permission;
use timbre_kernel::{Fallible, Port};

/// Permission required to access authenticated OpenSubsonic endpoints.
pub const LISTEN: Permission = Permission::new("subsonic.listen");

/// Credential scheme owned by `subsonic_legacy` for Subsonic `u`+`t`+`s` auth.
pub const LEGACY_TOKEN_SCHEME: SchemeName = SchemeName::new("subsonic.legacy_token");

/// Subsonic API protocol version advertised in every envelope.
pub const API_VERSION: &str = "1.16.1";

/// Server type name advertised in OpenSubsonic envelopes.
pub const SERVER_TYPE: &str = "timbre";

/// Server version string advertised in OpenSubsonic envelopes.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Optional XML serializer registered by `subsonic_legacy`.
///
/// When present, requests asking for `f=xml` (or omitting `f`) render XML
/// through this port; when absent, omitted `f` defaults to JSON and explicit
/// `f=xml` answers a Subsonic error.
pub trait SubsonicXml: Port {
    /// Render `envelope` as a UTF-8 Subsonic XML 1.0 document.
    ///
    /// # Errors
    /// Returns a failure if serialization cannot complete.
    fn render(&self, envelope: &model::Envelope) -> Fallible<Vec<u8>>;
}
