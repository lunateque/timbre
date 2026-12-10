//! SSRF-guarded HLS segment streaming with `Fmp4` `#EXT-X-MAP` prepending,
//! packed-audio `ID3v2` stripping, container byte-sniffing, and mid-stream
//! manifest refresh with `FormatChanged` protection.

use super::refresh::{FetchedStep, StepContext, StepTarget, fetch_with_optional_refresh};
use super::sniff::{Id3Stripper, canonical_init_map_key, sniff_container};
use super::{HlsContainer, HlsPlaylist, seek_segment};
use crate::client::Fetcher;
use crate::failures::FetchFailure;
use crate::headers::validate_plugin_headers;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use timbre_kernel::http::Chunks;
use timbre_kernel::media::ByteSpan;
use timbre_kernel::{BoxFuture, Ctx, Fallible, Secret};

/// Hard cap on mid-stream manifest refreshes to prevent re-locate storms.
const MAX_STREAM_REFRESHES: u8 = 3;

/// Fresh signed manifest target returned by an [`HlsRefreshFn`] callback.
#[derive(Clone)]
pub struct HlsRefreshTarget {
    /// Fresh signed HLS media playlist URL.
    pub manifest_url: Secret<String>,
    /// Fresh plugin-supplied request headers for manifest and segments.
    pub headers: Secret<Vec<(String, String)>>,
}

/// Async callback invoked by [`stream_hls_segments`] when a segment expires
/// (`HTTP 401/403/410`) and the signed manifest URL itself must be re-resolved.
pub type HlsRefreshFn = Arc<dyn Fn() -> BoxFuture<Fallible<HlsRefreshTarget>> + Send + Sync>;

/// Strategy used to refresh expired HLS segment URLs mid-stream.
#[derive(Clone, Default)]
pub enum HlsRefresher {
    /// Do not attempt manifest refreshes on `401`/`403`/`410`.
    #[default]
    None,
    /// Re-fetch the same static manifest URL.
    StaticUrl(Secret<String>),
    /// Invoke an async resolver (for example re-calling provider `locate`) to
    /// obtain a fresh signed manifest URL and headers.
    Resolve(HlsRefreshFn),
}

/// Request parameters for [`stream_hls_segments`].
#[derive(Clone)]
pub struct HlsStreamRequest {
    /// Initial parsed media playlist.
    pub playlist: HlsPlaylist,
    /// Optional plugin-declared container hint used when segment URLs lack file
    /// extensions and cross-checked against sniffed audio bytes.
    pub declared_container: Option<HlsContainer>,
    /// Playback seek offset mapped via [`seek_segment`].
    pub offset: Duration,
    /// Optional plugin-supplied headers forwarded to segment fetches.
    pub headers: Secret<Vec<(String, String)>>,
    /// Strategy for refreshing expired segment URLs on HTTP `401`/`403`/`410`.
    pub refresher: HlsRefresher,
}

impl fmt::Debug for HlsStreamRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HlsStreamRequest")
            .field("segments", &self.playlist.segments.len())
            .field("container", &self.playlist.container)
            .field("declared_container", &self.declared_container)
            .field("offset", &self.offset)
            .field("headers", &self.headers)
            .field(
                "has_refresher",
                &!matches!(self.refresher, HlsRefresher::None),
            )
            .finish()
    }
}

/// Opened HLS raw-copy stream ready to hand directly to an HTTP response body.
pub struct HlsStream {
    /// Actual start timestamp of `start_segment` (`<= requested offset`).
    pub actual_start: Duration,
    /// Zero-based index of the first segment streamed.
    pub start_segment: usize,
    /// Effective container family of the streamed bytes.
    pub container: HlsContainer,
    /// Concatenated stream of `#EXT-X-MAP` (for `Fmp4`) and media segments.
    pub body: Pin<Box<dyn Chunks + Send + Sync>>,
}

/// Open a raw-copy HLS segment stream backed by the SSRF-guarded [`Fetcher`].
///
/// For `HlsContainer::Fmp4`, fetches and validates the `#EXT-X-MAP` init
/// segment (blocking HE-AAC and mismatched containers) and deduplicates by
/// canonical URL path + byte range so query-token rotation never re-emits
/// `ftyp+moov` mid-stream. For `Mp3` and `Adts`, strips RFC 8216 section 3.4 leading
/// `ID3v2` tags from every segment and sniffs the first audio frame against the
/// effective container.
///
/// # Errors
/// Returns `fetch.unsupported_container`, `fetch.format_changed`, or
/// `fetch.invalid_header`.
pub fn stream_hls_segments(
    ctx: Ctx,
    fetcher: Arc<Fetcher>,
    req: HlsStreamRequest,
) -> Fallible<HlsStream> {
    let effective = req.playlist.effective_container(req.declared_container)?;
    let _ = validate_plugin_headers(req.headers.expose())?;

    let (start_segment, actual_start) = seek_segment(&req.playlist, req.offset);
    let stream = HlsChunkStream {
        inner: Mutex::new(HlsStreamState {
            ctx,
            fetcher,
            playlist: req.playlist,
            effective_container: effective,
            declared_container: req.declared_container,
            headers: req.headers,
            refresher: req.refresher,
            refreshes_used: 0,
            next_index: start_segment,
            sent_init_map_key: None,
            sniffed_audio: false,
            stage: Stage::Idle,
        }),
    };

    Ok(HlsStream {
        actual_start,
        start_segment,
        container: effective,
        body: Box::pin(stream),
    })
}

enum Stage {
    Idle,
    Fetching(Pin<Box<dyn Future<Output = Fallible<FetchedStep>> + Send>>),
    Streaming {
        chunks: Pin<Box<dyn Chunks + Send + Sync>>,
        stripper: Option<Id3Stripper>,
    },
    Done,
}

struct HlsStreamState {
    ctx: Ctx,
    fetcher: Arc<Fetcher>,
    playlist: HlsPlaylist,
    effective_container: HlsContainer,
    declared_container: Option<HlsContainer>,
    headers: Secret<Vec<(String, String)>>,
    refresher: HlsRefresher,
    refreshes_used: u8,
    next_index: usize,
    sent_init_map_key: Option<(String, Option<ByteSpan>)>,
    sniffed_audio: bool,
    stage: Stage,
}

struct HlsChunkStream {
    inner: Mutex<HlsStreamState>,
}

impl HlsStreamState {
    fn check_first_audio(&mut self, bytes: &[u8]) -> Fallible {
        if self.sniffed_audio {
            return Ok(());
        }
        self.sniffed_audio = true;
        validate_sniffed(bytes, self.effective_container)
    }

    fn apply_fetched(&mut self, step: FetchedStep) {
        if step.did_refresh {
            self.refreshes_used = self.refreshes_used.saturating_add(1);
        }
        if let Some(updated) = step.refreshed_playlist {
            self.playlist = updated;
        }
        if let Some(updated_headers) = step.refreshed_headers {
            self.headers = updated_headers;
        }
        if let Some(map_key) = step.sent_init_map_key {
            self.sent_init_map_key = Some(map_key);
        }
        let is_segment = step.advance_segment;
        if is_segment {
            self.next_index += 1;
        }
        let strip_id3 = is_segment
            && matches!(
                self.effective_container,
                HlsContainer::Mp3 | HlsContainer::Adts
            );
        self.stage = Stage::Streaming {
            chunks: step.body,
            stripper: strip_id3.then(Id3Stripper::new),
        };
    }

    fn start_next_step(&mut self) -> bool {
        let Some(target) = next_step_target(self) else {
            self.stage = Stage::Done;
            return false;
        };
        let step_ctx = StepContext {
            ctx: self.ctx.clone(),
            fetcher: Arc::clone(&self.fetcher),
            playlist: self.playlist.clone(),
            effective_container: self.effective_container,
            declared_container: self.declared_container,
            headers: self.headers.clone(),
            refresher: self.refresher.clone(),
            allow_refresh: self.refreshes_used < MAX_STREAM_REFRESHES,
        };
        self.stage = Stage::Fetching(Box::pin(fetch_with_optional_refresh(step_ctx, target)));
        true
    }
}

impl Chunks for HlsChunkStream {
    fn poll_chunk(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Fallible<Vec<u8>>>> {
        let state = self
            .get_mut()
            .inner
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);

        loop {
            match &mut state.stage {
                Stage::Done => return Poll::Ready(None),
                Stage::Streaming { chunks, stripper } => match chunks.as_mut().poll_chunk(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Some(Ok(raw))) => {
                        let out = match stripper.as_mut() {
                            Some(id3) => id3.feed(raw),
                            None => raw,
                        };
                        if out.is_empty() {
                            continue;
                        }
                        if let Err(err) = state.check_first_audio(&out) {
                            state.stage = Stage::Done;
                            return Poll::Ready(Some(Err(err)));
                        }
                        return Poll::Ready(Some(Ok(out)));
                    }
                    Poll::Ready(Some(Err(err))) => {
                        state.stage = Stage::Done;
                        return Poll::Ready(Some(Err(err)));
                    }
                    Poll::Ready(None) => {
                        let tail = stripper.as_mut().map_or_else(Vec::new, Id3Stripper::finish);
                        state.stage = Stage::Idle;
                        if !tail.is_empty() {
                            if let Err(err) = state.check_first_audio(&tail) {
                                state.stage = Stage::Done;
                                return Poll::Ready(Some(Err(err)));
                            }
                            return Poll::Ready(Some(Ok(tail)));
                        }
                    }
                },
                Stage::Fetching(fut) => match fut.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(step)) => state.apply_fetched(step),
                    Poll::Ready(Err(err)) => {
                        state.stage = Stage::Done;
                        return Poll::Ready(Some(Err(err)));
                    }
                },
                Stage::Idle => {
                    if !state.start_next_step() {
                        return Poll::Ready(None);
                    }
                }
            }
        }
    }
}

fn validate_sniffed(bytes: &[u8], expected: HlsContainer) -> Fallible {
    let Some(sniffed) = sniff_container(bytes) else {
        return Ok(());
    };
    if sniffed == HlsContainer::MpegTs {
        return Err(FetchFailure::UnsupportedContainer {
            container: sniffed.as_str().to_owned(),
        }
        .boxed());
    }
    if sniffed != expected {
        return Err(FetchFailure::FormatChanged {
            reason: format!(
                "HLS audio bytes sniffed as {} instead of {}",
                sniffed.as_str(),
                expected.as_str()
            ),
        }
        .boxed());
    }
    Ok(())
}

fn next_step_target(state: &HlsStreamState) -> Option<StepTarget> {
    let segment = state.playlist.segments.get(state.next_index)?;
    let seg_index = state.next_index;
    if state.effective_container == HlsContainer::Fmp4 {
        let target_map = segment
            .init_map_uri
            .as_deref()
            .or(state.playlist.init_map_uri.as_deref());
        let target_range = segment
            .init_map_byte_range
            .or(state.playlist.init_map_byte_range);
        if let Some(uri) = target_map {
            let key = canonical_init_map_key(uri, target_range);
            if state.sent_init_map_key.as_ref() != Some(&key) {
                return Some(StepTarget::InitMap {
                    index: seg_index,
                    uri: uri.to_owned(),
                    range: target_range,
                });
            }
        }
    }
    Some(StepTarget::Segment {
        index: seg_index,
        uri: segment.uri.clone(),
        range: segment.byte_range,
    })
}
