//! Protocol-independent audio delivery and transcode negotiation.

use crate::http::Chunks;
use crate::{BoxFuture, Ctx, Fallible, Port};
use std::borrow::Cow;
use std::pin::Pin;
use std::time::{Duration, SystemTime};

/// An inclusive byte range `[start, end]` with a non-overflowing length.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ByteSpan {
    start: u64,
    end: u64,
}

impl ByteSpan {
    /// Build an inclusive byte range `[start, end]`, rejecting inverted bounds
    /// and the full `0..=u64::MAX` span whose byte count exceeds `u64::MAX`.
    #[must_use]
    pub const fn new(start: u64, end: u64) -> Option<Self> {
        if start > end || (start == 0 && end == u64::MAX) {
            return None;
        }
        Some(Self { start, end })
    }

    /// Inclusive first byte offset.
    #[must_use]
    pub const fn start(self) -> u64 {
        self.start
    }

    /// Inclusive last byte offset.
    #[must_use]
    pub const fn end(self) -> u64 {
        self.end
    }

    /// Number of bytes covered by the span (`end - start + 1`).
    #[must_use]
    pub const fn len(self) -> u64 {
        (self.end - self.start) + 1
    }

    /// A valid inclusive span always covers at least one byte.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        false
    }
}

/// Opaque strong version token for a stored media file.
///
/// Stored as lowercase ASCII hex with no quotes or control bytes so HTTP
/// adapters can quote it directly as a strong `ETag` and native protocols can
/// compare it as a cache key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AssetValidator(String);

impl AssetValidator {
    /// Encode raw version bytes into a lowercase hex validator token.
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len().saturating_mul(2));
        for &byte in bytes {
            let hi = usize::from(byte >> 4);
            let lo = usize::from(byte & 0x0f);
            if let (Some(&a), Some(&b)) = (HEX.get(hi), HEX.get(lo)) {
                out.push(char::from(a));
                out.push(char::from(b));
            }
        }
        Self(out)
    }

    /// Raw lowercase hex token without quotes.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Metadata read from an opened direct-delivery audio source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetMeta {
    /// Live byte size read from the open file descriptor or remote locator.
    pub size: u64,
    /// Last modification timestamp when known (`None` for remote sources,
    /// omitting `Last-Modified` and skipping `If-Modified-Since` evaluation).
    pub modified: Option<SystemTime>,
    /// Strong file-version validator for conditional requests and `If-Range`.
    pub validator: AssetValidator,
    /// Media MIME type.
    pub mime: Cow<'static, str>,
    /// Canonical container identifier.
    pub container: String,
    /// Canonical audio codec identifier.
    pub codec: String,
}

/// How the caller decided to satisfy a direct-asset request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Deliver the entire file.
    Full,
    /// Deliver one inclusive byte span.
    Partial(ByteSpan),
    /// Conditional validator matched; deliver no body.
    NotModified,
    /// Requested byte range cannot be satisfied; deliver no body.
    Unsatisfiable,
    /// Caller asked for metadata only; deliver no body.
    HeadOnly,
}

impl Outcome {
    /// Stable lowercase label recorded in `stream.audio_served`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Partial(_) => "partial",
            Self::NotModified => "not_modified",
            Self::Unsatisfiable => "unsatisfiable",
            Self::HeadOnly => "head_only",
        }
    }
}

/// Summary of the byte range a caller asked for, for audit logging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeAsk {
    /// No range was requested.
    None,
    /// One inclusive byte span was requested.
    Single(ByteSpan),
    /// Multiple disjoint ranges were requested (count capped to `u16::MAX`).
    Multi(u16),
    /// A range header was present but malformed or used an unknown unit.
    Invalid,
}

/// An opened, verified audio file ready for direct delivery.
///
/// Dropping an [`Asset`] without calling [`Asset::deliver`] records an error
/// outcome in the audio request log.
pub trait Asset: Send + Sync {
    /// Metadata captured from the opened file descriptor.
    fn meta(&self) -> &AssetMeta;

    /// Consume the asset under `outcome`, returning a byte stream for
    /// [`Outcome::Full`] and [`Outcome::Partial`], or `None` for bodyless
    /// outcomes while finalizing the audio request log.
    fn deliver(
        self: Box<Self>,
        outcome: Outcome,
        asked: RangeAsk,
        client: Option<&str>,
    ) -> Option<Pin<Box<dyn Chunks + Send + Sync>>>;
}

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
    /// Transcode on the fly with parameters guaranteed to match [`Media::transcode`].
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

/// Audio streaming and transcode negotiation provided by the `stream` module.
pub trait Media: Port {
    /// Open and verify a catalog track for direct byte delivery.
    fn open(&self, ctx: &Ctx, track: &str) -> BoxFuture<Fallible<Box<dyn Asset>>>;

    /// Set up a streaming transcode (or `head_only` probe) for a catalog track.
    fn transcode(&self, ctx: &Ctx, req: TranscodeRequest) -> BoxFuture<Fallible<Transcoded>>;

    /// Decide whether `track` can play directly or should be transcoded for `caps`.
    fn decide(
        &self,
        ctx: &Ctx,
        track: &str,
        caps: ClientCapabilities,
    ) -> BoxFuture<Fallible<PlaybackDecision>>;
}

#[cfg(test)]
mod tests {
    use super::{AssetValidator, ByteSpan};

    #[test]
    fn byte_span_validates_bounds_and_avoids_len_overflow() {
        assert!(ByteSpan::new(5, 4).is_none());
        assert!(ByteSpan::new(0, u64::MAX).is_none());
        let single = ByteSpan::new(7, 7).expect("single byte");
        assert_eq!(single.start(), 7);
        assert_eq!(single.end(), 7);
        assert_eq!(single.len(), 1);
        let top = ByteSpan::new(1, u64::MAX).expect("max representable span");
        assert_eq!(top.len(), u64::MAX);
    }

    #[test]
    fn asset_validator_encodes_lowercase_hex() {
        let v = AssetValidator::from_bytes(&[0x00, 0xab, 0xff]);
        assert_eq!(v.as_str(), "00abff");
    }
}
