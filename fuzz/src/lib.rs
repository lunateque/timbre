//! Fuzz targets over Timbre's outside-facing parsers.
//!
//! Every exercise function drives the shipped parser through the crate's
//! `fuzzing` seam - no copies, so a parser change cannot silently leave the
//! fuzzing behind - and asserts contract invariants rather than mere
//! crash-freedom: round trips that must return the input's pairs unchanged,
//! and differential checks that re-derive the answer from the documented
//! contract and compare.
//!
//! The `nightly` binaries in `fuzz_targets/` are thin `fuzz_target!` shells
//! around these functions; `tests/corpus.rs` replays the same functions over
//! the checked-in corpus on stable, so `just ci` keeps a smoke run without a
//! nightly toolchain. Harness code is test code: an assertion *is* the
//! oracle, so `assert!`/`expect` live here exactly where the shipped crates
//! would forbid them.

pub mod api_key;
pub mod byteserve;
pub mod codec;
pub mod config;
pub mod hls_m3u8;
pub mod http;
pub mod identity;
pub mod image;
pub mod log_filter;
pub mod lyrics;
pub mod provider_frame;
pub mod proxy;
pub mod radio;
pub mod subsonic;
pub mod tags;
pub mod tls;

pub use api_key::api_key;
pub use byteserve::{http_cond, range_parse};
pub use codec::{ogg_mux_roundtrip, resampler_invariance};
pub use config::config;
pub use hls_m3u8::hls_m3u8;
pub use http::{form_roundtrip, http_head};
pub use identity::identity;
pub use image::image_thumbnail;
pub use log_filter::log_filter;
pub use lyrics::lrc_parse;
pub use provider_frame::provider_frame;
pub use proxy::proxy;
pub use radio::{icy_deinterleave, radio_playlist};
pub use subsonic::{subsonic_params, subsonic_xml};
pub use tags::tags_read;
pub use tls::x509_validity;
