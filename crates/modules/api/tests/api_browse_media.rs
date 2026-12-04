//! Behavioral tests for browsing, lyrics, folders, scan RBAC, streaming,
//! transcoding, and artwork caching.

mod support;

use support::catalog::ART_HASH_ID;
use support::{Features, Harness, drain};
use timbre_kernel::http::Method;
use timbre_kernel::media::TargetCodec;

#[test]
fn browsing_lyrics_folders_and_scan_permissions() {
    let h = Harness::new(Features::default(), "");
    let alice = [("x-timbre-key", "alice_key")];
    let bob = [("x-timbre-key", "bob_key")];

    let (st, track) = h.json(Method::Get, "/api/v1/tracks/tr1", &[], &alice, &[]);
    assert_eq!(st, 200);
    assert_eq!(track["title"], "Dawn");
    assert_eq!(track["credits"][0]["join_phrase"], " feat. ");
    assert_eq!(track["works"][0], "Suite No. 1");
    assert_eq!(track["movements"][0]["name"], "Prelude");
    assert_eq!(track["replay_gain"]["track_gain"], -4.5);
    assert_eq!(track["validator"], "deadbeef01");

    let (st, lyrics) = h.json(Method::Get, "/api/v1/tracks/tr1/lyrics", &[], &alice, &[]);
    assert_eq!(st, 200);
    assert_eq!(lyrics["lyrics"][0]["lines"][0]["words"][0]["text"], "Lead ");
    assert_eq!(
        lyrics["lyrics"][0]["lines"][0]["words"][0]["start_ms"],
        1000
    );

    let (st, roots) = h.json(Method::Get, "/api/v1/folders", &[], &alice, &[]);
    assert_eq!(st, 200);
    assert_eq!(roots["items"][0]["name"], "music-library");
    assert!(!roots.to_string().contains("/private/srv"));

    let (st, dir) = h.json(Method::Get, "/api/v1/folders/f1", &[], &alice, &[]);
    assert_eq!(st, 200);
    assert_eq!(dir["relative_path"], "Aurora/First Light");
    assert_eq!(dir["children"]["items"][1]["kind"], "audio");
    assert_eq!(dir["children"]["items"][1]["track_id"], "tr1");

    let not_mod = h.send(
        Method::Get,
        "/api/v1/folders/f1",
        &[("if_modified_since", "7")],
        &alice,
        &[],
        false,
    );
    assert_eq!(not_mod.status, 304);

    let (st, bad) = h.json(
        Method::Get,
        "/api/v1/albums",
        &[("starred", "true"), ("sort", "year")],
        &alice,
        &[],
    );
    assert_eq!(st, 400);
    assert_eq!(bad["error"]["code"], "api.invalid_param");

    // Explicit sort modes must not silently ignore genre or year filters.
    for query in [
        &[("sort", "name"), ("genre", "Ambient")][..],
        &[("sort", "name"), ("from_year", "2020")][..],
        &[("sort", "newest"), ("genre", "Ambient")][..],
        &[("sort", "year"), ("genre", "Ambient")][..],
        &[("cursor", "1"), ("offset", "0")][..],
    ] {
        let (st, err) = h.json(Method::Get, "/api/v1/albums", query, &alice, &[]);
        assert_eq!(st, 400, "expected 400 for {query:?}");
        assert_eq!(err["error"]["code"], "api.invalid_param");
    }

    // Cursor pagination follows `PageWire.next_cursor` cleanly.
    let (st, p1) = h.json(
        Method::Get,
        "/api/v1/albums",
        &[("limit", "1")],
        &alice,
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(p1["items"][0]["id"], "al1");
    assert_eq!(p1["next_cursor"], "1");
    let (st, p2) = h.json(
        Method::Get,
        "/api/v1/albums",
        &[("cursor", "1"), ("limit", "1")],
        &alice,
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(p2["offset"], 1);
    assert_eq!(p2["items"][0]["id"], "al2");
    assert!(p2["next_cursor"].is_null());

    let (st, status) = h.json(Method::Get, "/api/v1/library/scan", &[], &bob, &[]);
    assert_eq!(st, 200);
    assert_eq!(status["tracks"], 1);

    let (st, denied) = h.json(Method::Post, "/api/v1/library/scan", &[], &bob, &[]);
    assert_eq!(st, 403);
    assert_eq!(denied["error"]["code"], "library.forbidden");

    let (st, started) = h.json(
        Method::Post,
        "/api/v1/library/scan",
        &[],
        &[
            ("x-timbre-key", "alice_key"),
            ("content-type", "application/json"),
        ],
        br#"{"full":true}"#,
    );
    assert_eq!(st, 200);
    assert_eq!(started["scanning"], true);
    assert_eq!(*h.catalog.last_scan_full.lock().unwrap(), Some(true));
}

#[test]
fn streaming_decision_and_transcode_respect_headers_and_device_profiles() {
    let h = Harness::new(Features::default(), "[api]\nmax_cover_art_size = 512\n");
    let alice = [("x-timbre-key", "alice_key")];
    let bob = [("x-timbre-key", "bob_key")];

    let partial = h.send(
        Method::Get,
        "/api/v1/stream/tr1",
        &[],
        &[("x-timbre-key", "alice_key"), ("range", "bytes=0-3")],
        &[],
        false,
    );
    assert_eq!(partial.status, 206);
    assert_eq!(
        partial.header("cache-control"),
        Some(b"private, no-cache".as_slice())
    );
    assert_eq!(
        partial.header("content-range"),
        Some(b"bytes 0-3/16".as_slice())
    );
    assert_eq!(drain(partial.body), b"0123");

    let head = h.send(Method::Head, "/api/v1/stream/tr1", &[], &alice, &[], false);
    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-length"), Some(b"16".as_slice()));
    assert_eq!(drain(head.body), b"");

    let (st, direct_dec) = h.json(
        Method::Post,
        "/api/v1/stream/tr1/decision",
        &[],
        &[
            ("x-timbre-key", "alice_key"),
            ("content-type", "application/json"),
        ],
        br#"{"direct_play_codecs":["flac","opus"],"max_bitrate_kbps":1411,"max_channels":2}"#,
    );
    assert_eq!(st, 200);
    assert_eq!(direct_dec["mode"], "direct");
    assert!(direct_dec["target"].is_null());

    let (st, tx_dec) = h.json(
        Method::Post,
        "/api/v1/stream/tr1/decision",
        &[],
        &[
            ("x-timbre-key", "alice_key"),
            ("content-type", "application/json"),
        ],
        br#"{"direct_play_codecs":["mp3"],"max_bitrate_kbps":192}"#,
    );
    assert_eq!(st, 200);
    assert_eq!(tx_dec["mode"], "transcode");
    assert_eq!(tx_dec["target"]["codec"], "opus");
    assert_eq!(tx_dec["target"]["bitrate_kbps"], 192);

    let (st, bob_dec) = h.json(Method::Post, "/api/v1/stream/tr1/decision", &[], &bob, &[]);
    assert_eq!(st, 200);
    assert_eq!(bob_dec["mode"], "transcode");
    assert_eq!(bob_dec["target"]["codec"], "aac");
    assert_eq!(bob_dec["target"]["bitrate_kbps"], 128);

    let tx_get = h.send(
        Method::Get,
        "/api/v1/stream/tr1/transcode",
        &[("offset_ms", "5000"), ("estimate_length", "true")],
        &bob,
        &[],
        false,
    );
    assert_eq!(tx_get.status, 200);
    assert_eq!(tx_get.header("cache-control"), Some(b"no-store".as_slice()));
    assert_eq!(tx_get.header("x-timbre-start-ms"), Some(b"4980".as_slice()));
    assert_eq!(tx_get.header("content-type"), Some(b"audio/aac".as_slice()));
    assert_eq!(tx_get.header("content-length"), Some(b"4096".as_slice()));
    assert_eq!(drain(tx_get.body), b"OggS-transcoded");
    let recorded = h.media.last_transcode.lock().unwrap().clone().unwrap();
    assert_eq!(recorded.codec, TargetCodec::Aac);
    assert_eq!(recorded.bitrate_kbps, Some(128));

    let tx_head = h.send(
        Method::Head,
        "/api/v1/stream/tr1/transcode",
        &[("codec", "opus"), ("offset_ms", "5000")],
        &alice,
        &[],
        false,
    );
    assert_eq!(tx_head.status, 200);
    assert_eq!(
        tx_head.header("x-timbre-start-ms"),
        Some(b"4980".as_slice())
    );
    assert_eq!(drain(tx_head.body), b"");
}

#[test]
fn artwork_cache_control_distinguishes_content_hashed_vs_mutable_ids() {
    let h = Harness::new(Features::default(), "[api]\nmax_cover_art_size = 512\n");
    let alice = [("x-timbre-key", "alice_key")];

    let art_path = format!("/api/v1/artwork/{ART_HASH_ID}");
    let art = h.send(
        Method::Get,
        &art_path,
        &[("size", "2400")],
        &alice,
        &[],
        false,
    );
    assert_eq!(art.status, 200);
    assert_eq!(*h.artwork.last_size.lock().unwrap(), Some(512));
    assert_eq!(
        art.header("cache-control"),
        Some(b"private, max-age=31536000, immutable".as_slice())
    );
    let etag = std::str::from_utf8(art.header("etag").unwrap())
        .unwrap()
        .to_owned();
    let art_304 = h.send(
        Method::Get,
        &art_path,
        &[],
        &[("x-timbre-key", "alice_key"), ("if-none-match", &etag)],
        &[],
        false,
    );
    assert_eq!(art_304.status, 304);

    let pl_art = h.send(
        Method::Get,
        "/api/v1/artwork/pl-pl1",
        &[],
        &alice,
        &[],
        false,
    );
    assert_eq!(pl_art.status, 200);
    assert_eq!(
        pl_art.header("cache-control"),
        Some(b"private, max-age=300, must-revalidate".as_slice())
    );

    let custom_art = h.send(
        Method::Head,
        "/api/v1/artwork/ar-custom",
        &[],
        &alice,
        &[],
        false,
    );
    assert_eq!(custom_art.status, 200);
    assert_eq!(
        custom_art.header("cache-control"),
        Some(b"private, max-age=300, must-revalidate".as_slice())
    );
    assert_eq!(custom_art.header("content-length"), Some(b"7".as_slice()));

    let (st, missing) = h.json(
        Method::Get,
        "/api/v1/artwork/al-999-missing",
        &[],
        &alice,
        &[],
    );
    assert_eq!(st, 404);
    assert_eq!(missing["error"]["code"], "library.not_found");

    // Multi-header `If-None-Match` matches tags on subsequent header lines.
    let multi_304 = h.send(
        Method::Get,
        &art_path,
        &[],
        &[
            ("x-timbre-key", "alice_key"),
            ("if-none-match", "\"unrelated\""),
            ("if-none-match", &etag),
        ],
        &[],
        false,
    );
    assert_eq!(multi_304.status, 304);
}

#[test]
fn artwork_propagates_5xx_failures_and_enforces_head_size_cap() {
    let h = Harness::new(Features::default(), "");
    let alice = [("x-timbre-key", "alice_key")];

    let (st, pl_err) = h.json(Method::Get, "/api/v1/artwork/pl-err503", &[], &alice, &[]);
    assert_eq!(st, 503);
    assert_eq!(pl_err["error"]["code"], "playlists.storage_failed");

    let (st, tr_err) = h.json(Method::Get, "/api/v1/artwork/pl-trerr", &[], &alice, &[]);
    assert_eq!(st, 500);
    assert_eq!(tr_err["error"]["code"], "playlists.storage_failed");
    h.kernel.flush_log();
    assert!(
        h.logs.text().contains(r#""event":"api.request_failed""#),
        "5xx playlist/track lookup must log api.request_failed"
    );

    let head_ok = h.send(
        Method::Head,
        "/api/v1/artwork/cache-ok",
        &[],
        &alice,
        &[],
        false,
    );
    assert_eq!(head_ok.status, 200);
    assert_eq!(head_ok.header("content-length"), Some(b"11".as_slice()));
    assert_eq!(drain(head_ok.body), b"");

    let (st, head_big) = h.json(
        Method::Head,
        "/api/v1/artwork/cache-oversize",
        &[],
        &alice,
        &[],
    );
    assert_eq!(st, 500);
    assert_eq!(head_big["error"]["code"], "api.media_io");
}

#[test]
fn decision_matrix_covers_extra_containers_and_honors_device_transcode_format() {
    let h = Harness::new(Features::default(), "");
    let alice_json = [
        ("x-timbre-key", "alice_key"),
        ("content-type", "application/json"),
    ];
    let bob_json = [
        ("x-timbre-key", "bob_key"),
        ("content-type", "application/json"),
    ];

    // mp4/flac, mp4/mp3, and aiff/alac all direct-play when client advertises codec names.
    for track_id in ["tr_mp4_flac", "tr_mp4_mp3", "tr_aiff_alac"] {
        let (st, dec) = h.json(
            Method::Post,
            &format!("/api/v1/stream/{track_id}/decision"),
            &[],
            &alice_json,
            br#"{"direct_play_codecs":["flac","mp3","alac"]}"#,
        );
        assert_eq!(st, 200, "decision for {track_id}");
        assert_eq!(dec["mode"], "direct", "expected direct play for {track_id}");
    }

    // Bob's device profile forces StreamFormat::Transcode(Aac) at 128 kbps:
    // FLAC must transcode to AAC even when client lists "flac", while an AAC
    // track within the cap can still direct-play.
    let (st, flac_dec) = h.json(
        Method::Post,
        "/api/v1/stream/tr1/decision",
        &[],
        &bob_json,
        br#"{"direct_play_codecs":["flac","aac"]}"#,
    );
    assert_eq!(st, 200);
    assert_eq!(flac_dec["mode"], "transcode");
    assert_eq!(flac_dec["target"]["codec"], "aac");

    let (st, aac_dec) = h.json(
        Method::Post,
        "/api/v1/stream/tr_aac/decision",
        &[],
        &bob_json,
        br#"{"direct_play_codecs":["flac","aac"]}"#,
    );
    assert_eq!(st, 200);
    assert_eq!(aac_dec["mode"], "direct");
}
