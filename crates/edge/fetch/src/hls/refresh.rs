//! Single-step HLS resource fetch with optional manifest refresh on HTTP 401/403.

use super::{
    HlsParseOptions, HlsPlaylist, parse_media_playlist_with_options, verify_playlist_compatible,
};
use crate::client::{FetchMethod, FetchRequest, FetchResponse, Fetcher};
use crate::failures::FetchFailure;
use std::sync::Arc;
use timbre_kernel::media::ByteSpan;
use timbre_kernel::{Ctx, Fallible, Secret};

pub(super) struct FetchedStep {
    pub(super) response: FetchResponse,
    pub(super) refreshed_playlist: Option<HlsPlaylist>,
    pub(super) sent_init_map: Option<String>,
    pub(super) advance_segment: bool,
}

pub(super) enum StepTarget {
    InitMap {
        index: usize,
        uri: String,
        range: Option<ByteSpan>,
    },
    Segment {
        index: usize,
        uri: String,
        range: Option<ByteSpan>,
    },
}

pub(super) async fn fetch_with_optional_refresh(
    ctx: Ctx,
    fetcher: Arc<Fetcher>,
    playlist: HlsPlaylist,
    headers: Secret<Vec<(String, String)>>,
    refresh_url: Option<Secret<String>>,
    target: StepTarget,
) -> Fallible<FetchedStep> {
    let (index, uri, range, is_init_map) = match target {
        StepTarget::InitMap { index, uri, range } => (index, uri, range, true),
        StepTarget::Segment { index, uri, range } => (index, uri, range, false),
    };

    let first_resp = fetcher
        .fetch(
            &ctx,
            FetchRequest {
                url: uri.clone(),
                method: FetchMethod::Get,
                range,
                headers: headers.clone(),
            },
        )
        .await?;

    if (200..300).contains(&first_resp.status) {
        return Ok(FetchedStep {
            response: first_resp,
            refreshed_playlist: None,
            sent_init_map: is_init_map.then_some(uri),
            advance_segment: !is_init_map,
        });
    }

    let is_auth_expired = matches!(first_resp.status, 401 | 403);
    let Some(manifest_secret) = refresh_url.filter(|_| is_auth_expired) else {
        return Err(FetchFailure::UpstreamError {
            reason: format!("HLS resource returned HTTP {}", first_resp.status),
        }
        .boxed());
    };
    drop(first_resp);

    refresh_and_retry(
        &ctx,
        &fetcher,
        &playlist,
        headers,
        manifest_secret.expose(),
        index,
        is_init_map,
    )
    .await
}

async fn refresh_and_retry(
    ctx: &Ctx,
    fetcher: &Fetcher,
    original: &HlsPlaylist,
    headers: Secret<Vec<(String, String)>>,
    manifest_url: &str,
    index: usize,
    is_init_map: bool,
) -> Fallible<FetchedStep> {
    let manifest_resp = fetcher
        .fetch_bytes(
            ctx,
            FetchRequest {
                url: manifest_url.to_owned(),
                method: FetchMethod::Get,
                range: None,
                headers: headers.clone(),
            },
        )
        .await?;

    if !(200..300).contains(&manifest_resp.status) {
        return Err(FetchFailure::UpstreamError {
            reason: format!(
                "HLS manifest refresh returned HTTP {}",
                manifest_resp.status
            ),
        }
        .boxed());
    }

    let manifest_text = std::str::from_utf8(&manifest_resp.bytes).map_err(|_| {
        FetchFailure::PlaylistInvalid {
            reason: "refreshed HLS playlist is not valid UTF-8".to_owned(),
        }
        .boxed()
    })?;
    let refreshed = parse_media_playlist_with_options(
        manifest_url,
        manifest_text,
        HlsParseOptions {
            allow_live: !original.is_vod,
        },
    )?;
    verify_playlist_compatible(original, &refreshed)?;

    let (retry_uri, retry_range) = resolve_retry_target(&refreshed, index, is_init_map)?;
    let retry_resp = fetcher
        .fetch(
            ctx,
            FetchRequest {
                url: retry_uri.clone(),
                method: FetchMethod::Get,
                range: retry_range,
                headers,
            },
        )
        .await?;

    if !(200..300).contains(&retry_resp.status) {
        return Err(FetchFailure::UpstreamError {
            reason: format!(
                "HLS resource returned HTTP {} after refresh",
                retry_resp.status
            ),
        }
        .boxed());
    }

    Ok(FetchedStep {
        response: retry_resp,
        refreshed_playlist: Some(refreshed),
        sent_init_map: is_init_map.then_some(retry_uri),
        advance_segment: !is_init_map,
    })
}

fn resolve_retry_target(
    refreshed: &HlsPlaylist,
    index: usize,
    is_init_map: bool,
) -> Fallible<(String, Option<ByteSpan>)> {
    let Some(seg) = refreshed.segments.get(index) else {
        return Err(FetchFailure::FormatChanged {
            reason: "refreshed HLS playlist no longer contains requested segment".to_owned(),
        }
        .boxed());
    };
    if is_init_map {
        let Some(map_uri) = seg
            .init_map_uri
            .as_deref()
            .or(refreshed.init_map_uri.as_deref())
        else {
            return Err(FetchFailure::FormatChanged {
                reason: "refreshed HLS playlist removed `#EXT-X-MAP`".to_owned(),
            }
            .boxed());
        };
        Ok((
            map_uri.to_owned(),
            seg.init_map_byte_range.or(refreshed.init_map_byte_range),
        ))
    } else {
        Ok((seg.uri.clone(), seg.byte_range))
    }
}
