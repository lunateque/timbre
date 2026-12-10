//! Unit tests for HLS media-playlist parsing, relative URI resolution,
//! `#EXTINF` seeking, container detection, DRM/live/master rejections, and
//! fuzzing parser contracts.

use std::time::Duration;
use timbre_edge_fetch::failures::{
    DRM_ENCRYPTED, LIVE_PLAYLIST_UNSUPPORTED, MASTER_PLAYLIST_UNSUPPORTED,
};
use timbre_edge_fetch::{
    HlsContainer, HlsParseOptions, parse_media_playlist, parse_media_playlist_with_options,
    seek_segment,
};

#[test]
fn parse_mp3_adts_and_fmp4_with_ext_x_map_and_relative_uris() {
    let mp3_manifest = "\
#EXTM3U
#EXT-X-VERSION:3
#EXT-X-TARGETDURATION:10
#EXT-X-MEDIA-SEQUENCE:4
#EXTINF:9.5,Track part 1
seg0.mp3?token=abc.ts
#EXTINF:10.0,
../alt/seg1.mp3
#EXTINF:5.250,
/root/seg2.mp3?sig=1
#EXTINF:4,
//cdn2.example.com/audio/seg3.mp3
#EXT-X-ENDLIST
";
    let mp3 = parse_media_playlist(
        "https://cdn.example.com/v1/tracks/index.m3u8?exp=123",
        mp3_manifest,
    )
    .expect("MP3 playlist parses");
    assert_eq!(mp3.media_sequence, 4);
    assert_eq!(mp3.target_duration, Some(Duration::from_secs(10)));
    assert_eq!(mp3.container, HlsContainer::Mp3);
    assert!(mp3.can_raw_copy());
    assert!(!mp3.needs_transcode());
    assert!(mp3.is_vod);
    assert_eq!(mp3.segments.len(), 4);
    assert_eq!(
        mp3.segments[0].uri,
        "https://cdn.example.com/v1/tracks/seg0.mp3?token=abc.ts"
    );
    assert_eq!(
        mp3.segments[1].uri,
        "https://cdn.example.com/v1/alt/seg1.mp3"
    );
    assert_eq!(
        mp3.segments[2].uri,
        "https://cdn.example.com/root/seg2.mp3?sig=1"
    );
    assert_eq!(
        mp3.segments[3].uri,
        "https://cdn2.example.com/audio/seg3.mp3"
    );
    assert_eq!(mp3.total_duration, Duration::from_millis(28_750));

    let adts_manifest = "\
#EXTM3U
#EXTINF:6.0,
chunk_0.aac
#EXTINF:6.0,
chunk_1.aac
#EXT-X-ENDLIST
";
    let adts = parse_media_playlist("https://cdn.example.com/adts.m3u8", adts_manifest)
        .expect("ADTS playlist parses");
    assert_eq!(adts.container, HlsContainer::Adts);
    assert!(adts.can_raw_copy());

    let fmp4_manifest = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MAP:URI=\"init/header.mp4?v=1\",BYTERANGE=\"720@0\"
#EXTINF:4.000,
frag_0.m4s
#EXTINF:4.000,
frag_1.m4s
#EXT-X-ENDLIST
";
    let fmp4 = parse_media_playlist("https://cdn.example.com/track/index.m3u8", fmp4_manifest)
        .expect("fMP4 playlist parses");
    assert_eq!(fmp4.container, HlsContainer::Fmp4);
    assert!(fmp4.can_raw_copy());
    assert_eq!(
        fmp4.init_map_uri.as_deref(),
        Some("https://cdn.example.com/track/init/header.mp4?v=1")
    );
    let br = fmp4.init_map_byte_range.expect("map byte range");
    assert_eq!(br.start(), 0);
    assert_eq!(br.end(), 719);
    assert_eq!(fmp4.segments[0].init_map_uri, fmp4.init_map_uri);
}

#[test]
fn seek_segment_hits_exact_boundaries_and_clamps_past_end() {
    let manifest = "\
#EXTM3U
#EXTINF:10.0,
s0.mp3
#EXTINF:5.5,
s1.mp3
#EXTINF:4.5,
s2.mp3
#EXT-X-ENDLIST
";
    let playlist = parse_media_playlist("https://cdn.example.com/p.m3u8", manifest).expect("parse");

    assert_eq!(seek_segment(&playlist, Duration::ZERO), (0, Duration::ZERO));
    assert_eq!(
        seek_segment(&playlist, Duration::from_millis(9_999)),
        (0, Duration::ZERO)
    );
    assert_eq!(
        seek_segment(&playlist, Duration::from_secs(10)),
        (1, Duration::from_secs(10))
    );
    assert_eq!(
        seek_segment(&playlist, Duration::from_millis(12_345)),
        (1, Duration::from_secs(10))
    );
    assert_eq!(
        seek_segment(&playlist, Duration::from_millis(15_500)),
        (2, Duration::from_millis(15_500))
    );
    assert_eq!(
        seek_segment(&playlist, Duration::from_secs(20)),
        (2, Duration::from_millis(15_500))
    );
    assert_eq!(
        seek_segment(&playlist, Duration::from_secs(999)),
        (2, Duration::from_millis(15_500))
    );
}

#[test]
fn rejects_master_live_and_encrypted_playlists() {
    let master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=128000,CODECS=\"mp4a.40.2\"
low.m3u8
";
    let err = parse_media_playlist("https://cdn.example.com/master.m3u8", master)
        .expect_err("master playlist rejected");
    assert_eq!(err.code(), MASTER_PLAYLIST_UNSUPPORTED);

    let live = "\
#EXTM3U
#EXTINF:6.0,
live0.aac
#EXTINF:6.0,
live1.aac
";
    let live_err = parse_media_playlist("https://cdn.example.com/live.m3u8", live)
        .expect_err("live playlist rejected by default");
    assert_eq!(live_err.code(), LIVE_PLAYLIST_UNSUPPORTED);

    let live_ok = parse_media_playlist_with_options(
        "https://cdn.example.com/live.m3u8",
        live,
        HlsParseOptions { allow_live: true },
    )
    .expect("live playlist accepted when allow_live is true");
    assert!(!live_ok.is_vod);
    assert_eq!(live_ok.segments.len(), 2);

    let aes = "\
#EXTM3U
#EXT-X-KEY:METHOD=AES-128,URI=\"https://cdn.example.com/key\"
#EXTINF:6.0,
s0.aac
#EXT-X-ENDLIST
";
    let aes_err = parse_media_playlist("https://cdn.example.com/aes.m3u8", aes)
        .expect_err("AES-128 rejected");
    assert_eq!(aes_err.code(), DRM_ENCRYPTED);

    let sample_aes = "\
#EXTM3U
#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://drm\"
#EXTINF:6.0,
s0.m4s
#EXT-X-ENDLIST
";
    let drm_err = parse_media_playlist("https://cdn.example.com/drm.m3u8", sample_aes)
        .expect_err("SAMPLE-AES rejected");
    assert_eq!(drm_err.code(), DRM_ENCRYPTED);

    let method_none = "\
#EXTM3U
#EXT-X-KEY:METHOD=NONE
#EXTINF:6.0,
s0.aac
#EXT-X-ENDLIST
";
    let unencrypted = parse_media_playlist("https://cdn.example.com/none.m3u8", method_none)
        .expect("METHOD=NONE accepted");
    assert_eq!(unencrypted.segments.len(), 1);
}

#[cfg(feature = "fuzzing")]
#[test]
fn fuzzing_hls_parse_and_url_contracts() {
    use timbre_edge_fetch::fuzzing;

    let valid = "#EXTM3U\n#EXTINF:3.25,\na.mp3\n#EXTINF:6.75,\nb.mp3\n#EXT-X-ENDLIST\n";
    let parsed = fuzzing::hls_parse("https://cdn.example.com/dir/index.m3u8", valid)
        .expect("valid playlist");
    assert!(parsed.is_vod);
    assert_eq!(parsed.segments.len(), 2);
    let summed: Duration = parsed.segments.iter().map(|s| s.duration).sum();
    assert_eq!(parsed.total_duration, summed);

    for offset in [
        Duration::ZERO,
        Duration::from_secs(3),
        Duration::from_millis(3_250),
        Duration::from_secs(10),
        Duration::MAX,
    ] {
        let (idx, start) = seek_segment(&parsed, offset);
        assert!(idx < parsed.segments.len());
        assert!(start <= offset);
    }

    for seg in &parsed.segments {
        let round_trip = fuzzing::parse_url(&seg.uri).expect("segment URI parses cleanly");
        assert_eq!(round_trip, seg.uri);
    }

    let resolved = fuzzing::resolve_url("https://cdn.example.com/a/b/index.m3u8", "../c/seg.mp3")
        .expect("resolve relative");
    assert_eq!(resolved, "https://cdn.example.com/a/c/seg.mp3");

    for bad in [
        "",
        "not a playlist",
        "#EXTM3U\n#EXTINF:-1,\na.mp3\n#EXT-X-ENDLIST",
        "#EXTM3U\n#EXTINF:NaN,\na.mp3\n#EXT-X-ENDLIST",
        "#EXTM3U\n#EXT-X-MAP:URI=\"unclosed\n#EXTINF:1,\na.m4s\n#EXT-X-ENDLIST",
    ] {
        assert!(fuzzing::hls_parse("https://cdn.example.com/i.m3u8", bad).is_err());
    }
}
