//! Pure-Rust streaming audio decoding, DSP, resampling, and transcoding edge.
#![warn(missing_docs)]

mod decode;
mod decode_opus;
mod decode_symphonia;
pub mod dsp;
mod encode_aac;
mod encode_mp3;
mod encode_opus;
pub mod failures;
#[cfg(feature = "fuzzing")]
pub mod fuzzing;
pub mod ogg;
mod ogg_seek;
mod opus_probe;
pub mod pipeline;
pub mod resample;
mod scan;
mod symphonia_probe;
mod tail;

pub use dsp::{
    MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_SAMPLE_RATE, choose_output_bitrate, choose_output_channels,
    choose_output_rate,
};
pub use encode_mp3::plan_cbr_mp3;
pub use encode_opus::{audio_pre_skip, cbr_packet_bytes, plan_cbr_opus};
pub use pipeline::{ProbeInfo, StepResult, TranscodeConfig, TranscodePipeline, probe_head_only};
