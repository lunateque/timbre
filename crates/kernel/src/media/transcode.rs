//! Transcoding and playback-negotiation contracts shared by `stream` and HTTP adapters.

use crate::http::Chunks;
use std::pin::Pin;
use std::time::Duration;

/// Output codec supported by the pure-Rust transcoding pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TargetCodec {
    /// Ogg Opus (RFC 7845).
    Opus,
    /// MPEG-1/2/2.5 Layer III.
    Mp3,
    /// AAC-LC in ADTS framing.
    Aac,
}

impl TargetCodec {
    /// The codec a format or container label names, as clients and
    /// operators spell it, case ignored.
    #[must_use]
    pub fn parse(label: &str) -> Option<Self> {
        [
            (Self::Opus, ["opus", "ogg"]),
            (Self::Mp3, ["mp3", "mpeg"]),
            (Self::Aac, ["aac", "adts"]),
        ]
        .into_iter()
        .find(|(_, names)| names.iter().any(|name| label.eq_ignore_ascii_case(name)))
        .map(|(codec, _)| codec)
    }

    /// Wire MIME type for transcoded output.
    #[must_use]
    pub const fn mime(self) -> &'static str {
        match self {
            Self::Opus => "audio/ogg",
            Self::Mp3 => "audio/mpeg",
            Self::Aac => "audio/aac",
        }
    }

    /// Canonical container identifier matching [`MediaSource`](crate::catalog::MediaSource).
    #[must_use]
    pub const fn container(self) -> &'static str {
        match self {
            Self::Opus => "ogg",
            Self::Mp3 => "mp3",
            Self::Aac => "aac",
        }
    }

    /// Canonical codec identifier matching [`MediaSource`](crate::catalog::MediaSource).
    #[must_use]
    pub const fn codec_name(self) -> &'static str {
        match self {
            Self::Opus => "opus",
            Self::Mp3 => "mp3",
            Self::Aac => "aac",
        }
    }
}

/// Parameters for on-the-fly audio transcoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscodeRequest {
    /// Opaque catalog track id.
    pub track_id: String,
    /// Requested output codec.
    pub codec: TargetCodec,
    /// Target bitrate in kbps, or `None` to use the stream module's default.
    pub bitrate_kbps: Option<u32>,
    /// Optional sample-rate ceiling in Hz.
    pub max_sample_rate: Option<u32>,
    /// Optional channel-count ceiling (1 for mono, 2 for stereo).
    pub max_channels: Option<u8>,
    /// Playback start offset into the source track.
    pub time_offset: Duration,
    /// Whether to compute an exact closed-form `Content-Length` when possible.
    pub estimate_content_length: bool,
    /// Probe and compute length without starting a decode/encode pipeline.
    pub head_only: bool,
    /// Optional client label recorded in the audio request log.
    pub client: Option<String>,
}

/// Result of setting up a transcoded audio response.
pub struct Transcoded {
    /// Wire MIME type of the encoded output.
    pub mime: &'static str,
    /// Exact byte length when requested and determinable, else `None`.
    pub content_length: Option<u64>,
    /// Actual playback start offset into the source track after container seeking.
    pub actual_start: Duration,
    /// Streamed audio chunks, or `None` for `head_only` requests.
    pub body: Option<Pin<Box<dyn Chunks + Send + Sync>>>,
}

/// One container and codec family a client can play directly without transcoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodecProfile {
    /// Canonical container identifier (for example `"flac"`, `"ogg"`, `"mp3"`).
    pub container: String,
    /// Accepted audio codec identifiers inside `container`.
    pub codecs: Vec<String>,
    /// Optional bitrate ceiling for this profile, in kbps.
    pub max_bitrate_kbps: Option<u32>,
    /// Optional channel ceiling for this profile.
    pub max_channels: Option<u8>,
    /// Optional sample-rate ceiling for this profile, in Hz.
    pub max_sample_rate: Option<u32>,
}

/// Playback capabilities advertised by a client for direct-vs-transcode choice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientCapabilities {
    /// Profiles playable without transcoding.
    pub direct_play: Vec<CodecProfile>,
    /// Preferred transcode target codecs in priority order.
    pub transcode_targets: Vec<TargetCodec>,
    /// Global direct-play bitrate ceiling in kbps.
    pub max_bitrate_kbps: Option<u32>,
    /// Optional separate bitrate ceiling for transcoded output in kbps.
    /// Falls back to `max_bitrate_kbps` when unset.
    pub max_transcode_bitrate_kbps: Option<u32>,
    /// Global direct-play channel ceiling.
    pub max_channels: Option<u8>,
    /// Optional separate channel ceiling for transcoded output.
    /// Falls back to `max_channels` when unset.
    pub max_transcode_channels: Option<u8>,
    /// Global direct-play sample-rate ceiling in Hz.
    pub max_sample_rate: Option<u32>,
    /// Optional separate sample-rate ceiling for transcoded output in Hz.
    /// Falls back to `max_sample_rate` when unset.
    pub max_transcode_sample_rate: Option<u32>,
}

/// Why a track could not be played directly under the client's capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscodeReason {
    /// The client did not list the track's container.
    UnsupportedContainer,
    /// The client listed the container, not the audio codec inside it.
    UnsupportedCodec,
    /// The source bitrate exceeds the client's ceiling.
    BitrateExceeded,
    /// The source channel count exceeds the client's ceiling.
    ChannelsExceeded,
    /// The source sample rate exceeds the client's ceiling.
    SampleRateExceeded,
}

/// Result of evaluating a track against a client's playback capabilities.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaybackDecision {
    /// Serve the original file bytes as stored.
    DirectPlay {
        /// Canonical source container.
        container: String,
        /// Canonical source codec.
        codec: String,
        /// Source bitrate in kbps, when known.
        bitrate_kbps: Option<u32>,
        /// Source sample rate in Hz, when known.
        sample_rate: Option<u32>,
        /// Source channel count, when known.
        channels: Option<u8>,
    },
    /// Transcode on the fly with parameters guaranteed to match [`Media::transcode`](super::Media::transcode).
    Transcode {
        /// Selected output codec.
        codec: TargetCodec,
        /// Output container identifier.
        container: &'static str,
        /// Effective output bitrate in kbps after validation.
        bitrate_kbps: u32,
        /// Output sample rate in Hz.
        sample_rate: u32,
        /// Output channel count.
        channels: u8,
        /// Primary reason direct play was not selected.
        reason: TranscodeReason,
    },
}
