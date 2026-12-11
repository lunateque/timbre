//! Behavioral regression tests for `/api/v1` decision defaults, codec matrix,
//! device transcode precedence, duplicate query parameter rejection, RFC 9110
//! `If-None-Match` wildcard rules, and multi-track playlist cover art lookup.

mod support;

use support::catalog::ART_HASH_ID;
use support::{Features, Harness};
use timbre_kernel::http::Method;

#[test]
fn decision_rejects_blind_direct_play_expands_codec_matrix_and_honors_device_transcode() {
    let h = Harness::new(Features::default(), "");
    let alice_json = [
        ("x-timbre-key", "alice_key"),
        ("content-type", "application/json"),
    ];
    let raw_json = [
        ("x-timbre-key", "raw_key"),
        ("content-type", "application/json"),
    ];
    let opus_json = [
        ("x-timbre-key", "opus_key"),
        ("content-type", "application/json"),
    ];

    // Empty `{}` decision on uncommon formats transcodes rather than blindly
    // assuming direct play, while explicit StreamFormat::Raw still direct-plays.
    for track_id in ["tr_wavpack", "tr_ape"] {
        let (st, dec) = h.json(
            Method::Post,
            &format!("/api/v1/stream/{track_id}/decision"),
            &[],
            &alice_json,
            b"{}",
        );
        assert_eq!(st, 200, "empty decision for {track_id}");
        assert_eq!(
            dec["mode"], "transcode",
            "omitted direct_play_codecs must transcode {track_id}"
        );

        let (st, raw_dec) = h.json(
            Method::Post,
            &format!("/api/v1/stream/{track_id}/decision"),
            &[],
            &raw_json,
            b"{}",
        );
        assert_eq!(st, 200, "raw decision for {track_id}");
        assert_eq!(
            raw_dec["mode"], "direct",
            "explicit StreamFormat::Raw must direct-play {track_id}"
        );
    }

    // Complete codec matrix covers wav/mp3, aiff/mp3, and aiff/pcm.
    for (track_id, body) in [
        ("tr_wav_mp3", r#"{"direct_play_codecs":["mp3"]}"#),
        ("tr_aiff_mp3", r#"{"direct_play_codecs":["mp3"]}"#),
        ("tr_aiff_pcm", r#"{"direct_play_codecs":["aiff"]}"#),
        ("tr_aiff_pcm", r#"{"direct_play_codecs":["pcm"]}"#),
    ] {
        let (st, dec) = h.json(
            Method::Post,
            &format!("/api/v1/stream/{track_id}/decision"),
            &[],
            &alice_json,
            body.as_bytes(),
        );
        assert_eq!(st, 200, "decision for {track_id} with {body}");
        assert_eq!(
            dec["mode"], "direct",
            "expected direct play for {track_id} with {body}"
        );
    }

    // Device StreamFormat::Transcode(Opus) overrides client `transcode_targets: ["aac"]`.
    let (st, forced) = h.json(
        Method::Post,
        "/api/v1/stream/tr1/decision",
        &[],
        &opus_json,
        br#"{"direct_play_codecs":["flac"],"transcode_targets":["aac"]}"#,
    );
    assert_eq!(st, 200);
    assert_eq!(forced["mode"], "transcode");
    assert_eq!(forced["target"]["codec"], "opus");
}

#[test]
fn duplicate_scalar_query_params_reject_conflicts_and_allow_identical_values() {
    let h = Harness::new(Features::default(), "");
    let alice = [("x-timbre-key", "alice_key")];

    for (path, query) in [
        ("/api/v1/albums", &[("limit", "1"), ("limit", "999")][..]),
        (
            "/api/v1/albums",
            &[("starred", "true"), ("starred", "bad")][..],
        ),
        (
            "/api/v1/albums",
            &[("sort", "name"), ("sort", "newest")][..],
        ),
        (
            "/api/v1/sync",
            &[("catalog_since", "0"), ("catalog_since", "5")][..],
        ),
    ] {
        let (st, err) = h.json(Method::Get, path, query, &alice, &[]);
        assert_eq!(st, 400, "expected 400 for {path} {query:?}");
        assert_eq!(err["error"]["code"], "api.invalid_param");
    }

    let (st, ok_albums) = h.json(
        Method::Get,
        "/api/v1/albums",
        &[("limit", "10"), ("limit", "10")],
        &alice,
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(ok_albums["limit"], 10);
}

#[test]
fn artwork_enforces_rfc9110_wildcard_inm_and_playlist_multi_track_cover_lookup() {
    let h = Harness::new(Features::default(), "");
    let art_path = format!("/api/v1/artwork/{ART_HASH_ID}");

    // Standalone `*` matches and returns 304.
    let star = h.send(
        Method::Get,
        &art_path,
        &[],
        &[("x-timbre-key", "alice_key"), ("if-none-match", "*")],
        &[],
        false,
    );
    assert_eq!(star.status, 304);

    // Wildcard combined with another tag (`"wrong", *`) must NOT return 304.
    let mixed = h.send(
        Method::Get,
        &art_path,
        &[],
        &[
            ("x-timbre-key", "alice_key"),
            ("if-none-match", r#""wrong", *"#),
        ],
        &[],
        false,
    );
    assert_eq!(mixed.status, 200);

    // `pl-pl_art2` has tracks `[tr_no_art, tr_no_art, tr1]` and resolves track 2's art.
    let pl_art = h.send(
        Method::Get,
        "/api/v1/artwork/pl-pl_art2",
        &[],
        &[("x-timbre-key", "alice_key")],
        &[],
        false,
    );
    assert_eq!(pl_art.status, 200);
    assert_eq!(pl_art.body.as_bytes().unwrap(), b"PNGDATA");
    assert_eq!(
        pl_art.header("cache-control"),
        Some(b"private, max-age=300, must-revalidate".as_slice())
    );

    // Track wire payload exposes canonical `container` and `codec`.
    let (st, track) = h.json(
        Method::Get,
        "/api/v1/tracks/tr1",
        &[],
        &[("x-timbre-key", "alice_key")],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(track["container"], "flac");
    assert_eq!(track["codec"], "flac");
}

#[test]
fn head_stream_errors_carry_the_failure_code_as_a_header() {
    let h = Harness::new(Features::default(), "");
    let alice = [("x-timbre-key", "alice_key")];
    let (st, body) = h.json(Method::Get, "/api/v1/stream/missing", &[], &alice, &[]);
    assert!(st >= 400, "unknown track must fail, got {st}");
    let code = body["error"]["code"].as_str().expect("error code");

    let head = h.send(
        Method::Head,
        "/api/v1/stream/missing",
        &[],
        &alice,
        &[],
        false,
    );
    assert_eq!(head.status, st);
    assert_eq!(head.header("x-timbre-error-code"), Some(code.as_bytes()));
}
