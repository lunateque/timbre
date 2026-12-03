//! Fuzzing entry points for XML 1.0 serialization and escaping contracts.

use timbre_edge_subsonic::model::Envelope;
use timbre_kernel::Fallible;

/// Render an `OpenSubsonic` envelope to UTF-8 XML 1.0 bytes.
///
/// # Errors
/// Returns `subsonic_legacy.response_too_large` when the rendered document
/// exceeds the 16 MiB cap.
pub fn render_envelope(envelope: &Envelope) -> Fallible<Vec<u8>> {
    crate::xml::render_envelope(envelope)
}

/// Escape an XML 1.0 attribute value and strip illegal control characters.
#[must_use]
pub fn escape_attr(input: &str) -> String {
    crate::xml::escape_attr(input)
}

/// Escape XML 1.0 text content and strip illegal control characters.
#[must_use]
pub fn escape_text(input: &str) -> String {
    crate::xml::escape_text(input)
}
