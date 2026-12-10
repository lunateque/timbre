//! SSRF-guarded HLS segment streaming with `Fmp4` `#EXT-X-MAP` prepending
//! and refreshed-playlist `FormatChanged` protection.

use super::refresh::{FetchedStep, StepTarget, fetch_with_optional_refresh};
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
use timbre_kernel::{Ctx, Fallible, Secret};

/// Verify that a re-resolved HLS playlist still matches the original stream's
/// container, init-map presence, segment count and per-segment `#EXTINF`
/// durations.
///
/// # Errors
/// Returns `fetch.format_changed` if any structural property differs.
pub fn verify_playlist_compatible(expected: &HlsPlaylist, refreshed: &HlsPlaylist) -> Fallible {
    if expected.container != refreshed.container {
        return Err(FetchFailure::FormatChanged {
            reason: format!(
                "HLS container changed from {} to {}",
                expected.container.as_str(),
                refreshed.container.as_str()
            ),
        }
        .boxed());
    }
    if expected.init_map_uri.is_some() != refreshed.init_map_uri.is_some() {
        return Err(FetchFailure::FormatChanged {
            reason: "HLS `#EXT-X-MAP` initialization segment presence changed".to_owned(),
        }
        .boxed());
    }
    if expected.segments.len() != refreshed.segments.len() {
        return Err(FetchFailure::FormatChanged {
            reason: format!(
                "HLS segment count changed from {} to {}",
                expected.segments.len(),
                refreshed.segments.len()
            ),
        }
        .boxed());
    }
    for (idx, (orig, next)) in expected
        .segments
        .iter()
        .zip(&refreshed.segments)
        .enumerate()
    {
        if orig.duration != next.duration {
            return Err(FetchFailure::FormatChanged {
                reason: format!(
                    "HLS segment {idx} duration changed from {}ms to {}ms",
                    orig.duration.as_millis(),
                    next.duration.as_millis()
                ),
            }
            .boxed());
        }
    }
    Ok(())
}

/// Request parameters for [`stream_hls_segments`].
#[derive(Clone)]
pub struct HlsStreamRequest {
    /// Initial parsed media playlist.
    pub playlist: HlsPlaylist,
    /// Playback seek offset mapped via [`seek_segment`].
    pub offset: Duration,
    /// Optional plugin-supplied headers forwarded to segment fetches.
    pub headers: Secret<Vec<(String, String)>>,
    /// Optional manifest URL re-fetched if a segment returns HTTP `401` or `403`.
    pub refresh_manifest_url: Option<Secret<String>>,
}

impl fmt::Debug for HlsStreamRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HlsStreamRequest")
            .field("segments", &self.playlist.segments.len())
            .field("container", &self.playlist.container)
            .field("offset", &self.offset)
            .field("headers", &self.headers)
            .field("has_refresh_url", &self.refresh_manifest_url.is_some())
            .finish()
    }
}

/// Opened HLS raw-copy stream ready to hand directly to an HTTP response body.
pub struct HlsStream {
    /// Actual start timestamp of `start_segment` (`<= requested offset`).
    pub actual_start: Duration,
    /// Zero-based index of the first segment streamed.
    pub start_segment: usize,
    /// Container family of the streamed bytes.
    pub container: HlsContainer,
    /// Concatenated stream of `#EXT-X-MAP` (for `Fmp4`) and media segments.
    pub body: Pin<Box<dyn Chunks + Send + Sync>>,
}

/// Open a raw-copy HLS segment stream backed by the SSRF-guarded [`Fetcher`].
///
/// For `HlsContainer::Fmp4`, automatically fetches and prepends the active
/// `#EXT-X-MAP` initialization segment before the first media segment (and
/// whenever the map URI changes). If `refresh_manifest_url` is supplied and a
/// segment expires with HTTP `401` or `403`, re-fetches and validates the
/// playlist with [`verify_playlist_compatible`], failing with
/// [`FetchFailure::FormatChanged`] if durations or structure differ.
///
/// # Errors
/// Returns `fetch.unsupported_container` if the playlist cannot be raw-copied
/// (`MpegTs`, `Unknown`, or `Fmp4` without `#EXT-X-MAP`), or `fetch.invalid_header`
/// if plugin headers are invalid.
pub fn stream_hls_segments(
    ctx: Ctx,
    fetcher: Arc<Fetcher>,
    req: HlsStreamRequest,
) -> Fallible<HlsStream> {
    if !req.playlist.can_raw_copy() {
        return Err(FetchFailure::UnsupportedContainer {
            container: req.playlist.container.as_str().to_owned(),
        }
        .boxed());
    }
    let _ = validate_plugin_headers(req.headers.expose())?;

    let (start_segment, actual_start) = seek_segment(&req.playlist, req.offset);
    let container = req.playlist.container;
    let stream = HlsChunkStream {
        inner: Mutex::new(HlsStreamState {
            ctx,
            fetcher,
            playlist: req.playlist,
            headers: req.headers,
            refresh_manifest_url: req.refresh_manifest_url,
            next_index: start_segment,
            sent_init_map_uri: None,
            stage: Stage::Idle,
        }),
    };

    Ok(HlsStream {
        actual_start,
        start_segment,
        container,
        body: Box::pin(stream),
    })
}

enum Stage {
    Idle,
    Fetching(Pin<Box<dyn Future<Output = Fallible<FetchedStep>> + Send>>),
    Streaming(Pin<Box<dyn Chunks + Send + Sync>>),
    Done,
}

struct HlsStreamState {
    ctx: Ctx,
    fetcher: Arc<Fetcher>,
    playlist: HlsPlaylist,
    headers: Secret<Vec<(String, String)>>,
    refresh_manifest_url: Option<Secret<String>>,
    next_index: usize,
    sent_init_map_uri: Option<String>,
    stage: Stage,
}

struct HlsChunkStream {
    inner: Mutex<HlsStreamState>,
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
                Stage::Streaming(chunks) => match chunks.as_mut().poll_chunk(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Some(Ok(bytes))) => return Poll::Ready(Some(Ok(bytes))),
                    Poll::Ready(Some(Err(err))) => {
                        state.stage = Stage::Done;
                        return Poll::Ready(Some(Err(err)));
                    }
                    Poll::Ready(None) => {
                        state.stage = Stage::Idle;
                    }
                },
                Stage::Fetching(fut) => match fut.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(step)) => {
                        if let Some(updated) = step.refreshed_playlist {
                            // Keep init-map deduplication intact across signed-URL refreshes.
                            if step.sent_init_map.is_none() && state.sent_init_map_uri.is_some() {
                                let refreshed_map = updated
                                    .segments
                                    .get(state.next_index)
                                    .and_then(|s| s.init_map_uri.as_deref())
                                    .or(updated.init_map_uri.as_deref())
                                    .map(str::to_owned);
                                if refreshed_map.is_some() {
                                    state.sent_init_map_uri = refreshed_map;
                                }
                            }
                            state.playlist = updated;
                        }
                        if let Some(map_uri) = step.sent_init_map {
                            state.sent_init_map_uri = Some(map_uri);
                        }
                        if step.advance_segment {
                            state.next_index += 1;
                        }
                        state.stage = Stage::Streaming(step.response.body);
                    }
                    Poll::Ready(Err(err)) => {
                        state.stage = Stage::Done;
                        return Poll::Ready(Some(Err(err)));
                    }
                },
                Stage::Idle => {
                    let Some(target) = next_step_target(state) else {
                        state.stage = Stage::Done;
                        return Poll::Ready(None);
                    };
                    let ctx = state.ctx.clone();
                    let fetcher = Arc::clone(&state.fetcher);
                    let playlist_snapshot = state.playlist.clone();
                    let headers = state.headers.clone();
                    let refresh_url = state.refresh_manifest_url.clone();

                    let fut = Box::pin(fetch_with_optional_refresh(
                        ctx,
                        fetcher,
                        playlist_snapshot,
                        headers,
                        refresh_url,
                        target,
                    ));
                    state.stage = Stage::Fetching(fut);
                }
            }
        }
    }
}

fn next_step_target(state: &HlsStreamState) -> Option<StepTarget> {
    let segment = state.playlist.segments.get(state.next_index)?;
    let seg_index = state.next_index;
    if state.playlist.container == HlsContainer::Fmp4 {
        let target_map = segment
            .init_map_uri
            .as_deref()
            .or(state.playlist.init_map_uri.as_deref());
        if let Some(uri) = target_map
            && state.sent_init_map_uri.as_deref() != Some(uri)
        {
            return Some(StepTarget::InitMap {
                index: seg_index,
                uri: uri.to_owned(),
                range: segment
                    .init_map_byte_range
                    .or(state.playlist.init_map_byte_range),
            });
        }
    }
    Some(StepTarget::Segment {
        index: seg_index,
        uri: segment.uri.clone(),
        range: segment.byte_range,
    })
}
