//! HTTP `Content-Range` parsing and bounded chunk capping for direct
//! `Locator::Http` streaming.

use crate::failures::ProvidersFailure;
use std::pin::Pin;
use std::task::{Context, Poll};
use timbre_edge_fetch::FetchResponse;
use timbre_kernel::Fallible;
use timbre_kernel::http::Chunks;

pub(super) fn parse_probe_total_size(resp: &FetchResponse) -> Fallible<u64> {
    match resp.status {
        206 => {
            let hdr = resp.header("content-range").ok_or_else(|| {
                ProvidersFailure::UpstreamError(
                    "HTTP 206 probe missing `Content-Range` header".to_owned(),
                )
                .boxed()
            })?;
            let (_, _, total) = parse_content_range(hdr)?;
            Ok(total)
        }
        200 => resp.content_length.ok_or_else(|| {
            ProvidersFailure::UpstreamError(
                "HTTP 200 probe missing `Content-Length` header".to_owned(),
            )
            .boxed()
        }),
        416 => resp
            .header("content-range")
            .and_then(parse_unsatisfiable_total)
            .ok_or_else(|| {
                ProvidersFailure::UpstreamError(
                    "HTTP 416 probe missing total size in `Content-Range`".to_owned(),
                )
                .boxed()
            }),
        other => Err(ProvidersFailure::UpstreamError(format!(
            "HTTP size probe returned status {other}"
        ))
        .boxed()),
    }
}

pub(super) fn parse_content_range(raw: &str) -> Fallible<(u64, u64, u64)> {
    let rest = raw.trim().strip_prefix("bytes ").ok_or_else(|| {
        ProvidersFailure::UpstreamError("invalid `Content-Range` unit".to_owned()).boxed()
    })?;
    let (span_part, total_part) = rest.split_once('/').ok_or_else(|| {
        ProvidersFailure::UpstreamError("invalid `Content-Range` slash".to_owned()).boxed()
    })?;
    let (start_s, end_s) = span_part.split_once('-').ok_or_else(|| {
        ProvidersFailure::UpstreamError("invalid `Content-Range` span".to_owned()).boxed()
    })?;
    let start = start_s.trim().parse::<u64>().map_err(|_| {
        ProvidersFailure::UpstreamError("invalid `Content-Range` start".to_owned()).boxed()
    })?;
    let end = end_s.trim().parse::<u64>().map_err(|_| {
        ProvidersFailure::UpstreamError("invalid `Content-Range` end".to_owned()).boxed()
    })?;
    let total = total_part.trim().parse::<u64>().map_err(|_| {
        ProvidersFailure::UpstreamError("invalid `Content-Range` total".to_owned()).boxed()
    })?;
    Ok((start, end, total))
}

pub(super) fn parse_unsatisfiable_total(raw: &str) -> Option<u64> {
    raw.trim().strip_prefix("bytes */")?.trim().parse().ok()
}

/// Caps streamed bytes to at most `remaining` bytes so a misbehaving upstream
/// can never overrun a client's declared `Content-Length`.
pub(super) struct CappedChunks {
    inner: Pin<Box<dyn Chunks + Send + Sync>>,
    remaining: u64,
}

impl CappedChunks {
    pub(super) fn new(inner: Pin<Box<dyn Chunks + Send + Sync>>, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
        }
    }
}

impl Chunks for CappedChunks {
    fn poll_chunk(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Fallible<Vec<u8>>>> {
        if self.remaining == 0 {
            return Poll::Ready(None);
        }
        match self.inner.as_mut().poll_chunk(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
            Poll::Ready(Some(Ok(mut bytes))) => {
                let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                if len > self.remaining {
                    let keep = usize::try_from(self.remaining).unwrap_or(bytes.len());
                    bytes.truncate(keep);
                    self.remaining = 0;
                } else {
                    self.remaining -= len;
                }
                Poll::Ready(Some(Ok(bytes)))
            }
        }
    }
}
