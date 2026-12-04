//! End-to-end assertion helpers shared by `crates/timbre/tests/api`.

#![expect(
    clippy::unwrap_used,
    reason = "integration assertions must fail the test loudly"
)]

use crate::harness::{ApiStack, drain};
use timbre_kernel::http::Method;

pub(crate) fn auth_and_scan(stack: &ApiStack, alice_key: &str, bob_key: &str, has_catalog: bool) {
    let (st, me) = stack.json(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("authorization", &format!("ApiKey {alice_key}"))],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(me.pointer("/user").unwrap(), "alice");
    assert_eq!(me.pointer("/device/label").unwrap(), "desktop");
    if has_catalog {
        let (st, denied) = stack.json(
            Method::Post,
            "/api/v1/library/scan",
            &[],
            &[("x-timbre-key", bob_key)],
            &[],
        );
        assert_eq!(st, 403);
        assert_eq!(denied.pointer("/error/code").unwrap(), "library.forbidden");
        let denials = stack.access_denials();
        assert!(
            denials.iter().any(|(client, user, perm)| {
                *client == std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
                    && user == "bob"
                    && perm == "library.scan"
            }),
            "403 from POST /api/v1/library/scan must publish AccessDenied: {denials:?}"
        );
    }
}

pub(crate) fn catalog_lyrics_and_folders(
    stack: &ApiStack,
    key: &str,
    has_folders: bool,
    has_artwork: bool,
) -> String {
    let auth = [("x-timbre-key", key)];

    // Cyrillic yo -> e search folding: query matches the scanned Cyrillic filename.
    let (st, search) = stack.json(Method::Get, "/api/v1/search", &[("q", "елка")], &auth, &[]);
    assert_eq!(st, 200);
    let track = search.pointer("/tracks/items/0").unwrap();
    let track_id = track.pointer("/id").unwrap().as_str().unwrap().to_owned();
    let cover_art = track
        .pointer("/cover_art_id")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        track
            .pointer("/validator")
            .and_then(|v| v.as_str())
            .is_some_and(|v| !v.is_empty())
    );
    assert_eq!(track.pointer("/container").unwrap(), "flac");
    assert_eq!(track.pointer("/codec").unwrap(), "flac");

    // Enhanced LRC leading-text WordCue preserved at line start timestamp.
    let (st, lyrics) = stack.json(
        Method::Get,
        &format!("/api/v1/tracks/{track_id}/lyrics"),
        &[],
        &auth,
        &[],
    );
    assert_eq!(st, 200);
    let words = lyrics
        .pointer("/lyrics/0/lines/0/words")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(words.len(), 2);
    assert_eq!(
        lyrics
            .pointer("/lyrics/0/lines/0/words/0/start_ms")
            .unwrap(),
        500
    );
    assert_eq!(
        lyrics.pointer("/lyrics/0/lines/0/words/0/text").unwrap(),
        "Lead "
    );
    assert_eq!(
        lyrics
            .pointer("/lyrics/0/lines/0/words/1/start_ms")
            .unwrap(),
        800
    );
    assert_eq!(
        lyrics.pointer("/lyrics/0/lines/0/words/1/text").unwrap(),
        "word"
    );

    if has_folders {
        let (st, roots) = stack.json(Method::Get, "/api/v1/folders", &[], &auth, &[]);
        assert_eq!(st, 200);
        assert_eq!(roots.pointer("/items/0/name").unwrap(), "music");
    } else {
        let (st, err) = stack.json(Method::Get, "/api/v1/folders", &[], &auth, &[]);
        assert_eq!(st, 501);
        assert_eq!(err.pointer("/error/code").unwrap(), "api.unavailable");
    }

    if has_artwork {
        let art = stack.send(
            Method::Get,
            &format!("/api/v1/artwork/{cover_art}"),
            &[],
            &auth,
            &[],
        );
        assert_eq!(art.status, 200);
        assert_eq!(
            art.header("cache-control"),
            Some(b"private, max-age=31536000, immutable".as_slice())
        );
        let etag = std::str::from_utf8(art.header("etag").unwrap())
            .unwrap()
            .to_owned();
        let art_304 = stack.send(
            Method::Get,
            &format!("/api/v1/artwork/{cover_art}"),
            &[],
            &[("x-timbre-key", key), ("if-none-match", &etag)],
            &[],
        );
        assert_eq!(art_304.status, 304);
    }

    track_id
}

pub(crate) fn media_and_transcode(stack: &ApiStack, key: &str, track_id: &str) {
    let auth = [("x-timbre-key", key)];

    let full_head = stack.send(
        Method::Head,
        &format!("/api/v1/stream/{track_id}"),
        &[],
        &auth,
        &[],
    );
    assert_eq!(full_head.status, 200);
    let etag = std::str::from_utf8(full_head.header("etag").unwrap())
        .unwrap()
        .to_owned();

    let range = stack.send(
        Method::Get,
        &format!("/api/v1/stream/{track_id}"),
        &[],
        &[
            ("x-timbre-key", key),
            ("range", "bytes=0-15"),
            ("if-range", &etag),
        ],
        &[],
    );
    assert_eq!(range.status, 206);
    assert_eq!(
        range.header("cache-control"),
        Some(b"private, no-cache".as_slice())
    );
    assert_eq!(drain(range.body).len(), 16);

    let (st, dec) = stack.json(
        Method::Post,
        &format!("/api/v1/stream/{track_id}/decision"),
        &[],
        &[("x-timbre-key", key), ("content-type", "application/json")],
        br#"{"direct_play_codecs":["mp3"],"max_bitrate_kbps":128}"#,
    );
    assert_eq!(st, 200);
    assert_eq!(dec.pointer("/mode").unwrap(), "transcode");
    assert_eq!(dec.pointer("/target/codec").unwrap(), "opus");

    let tx = stack.send(
        Method::Get,
        &format!("/api/v1/stream/{track_id}/transcode"),
        &[("codec", "opus"), ("bitrate", "96")],
        &auth,
        &[],
    );
    assert_eq!(tx.status, 200);
    assert_eq!(tx.header("cache-control"), Some(b"no-store".as_slice()));
    assert_eq!(tx.header("x-timbre-start-ms"), Some(b"0".as_slice()));
    assert!(drain(tx.body).starts_with(b"OggS"));

    let tx_head = stack.send(
        Method::Head,
        &format!("/api/v1/stream/{track_id}/transcode"),
        &[("codec", "opus"), ("bitrate", "96")],
        &auth,
        &[],
    );
    assert_eq!(tx_head.status, 200);
    assert_eq!(tx_head.header("x-timbre-start-ms"), Some(b"0".as_slice()));
    assert_eq!(drain(tx_head.body), b"");
}

pub(crate) fn activity_and_playlists(
    stack: &ApiStack,
    key: &str,
    track_id: &str,
    has_activity: bool,
    has_playlists: bool,
) {
    let auth = [("x-timbre-key", key)];
    let json_hdr = [("x-timbre-key", key), ("content-type", "application/json")];

    if has_activity {
        let payload = format!(r#"{{"track_id":"{track_id}","op_id":"dedup-key-1"}}"#);
        for _ in 0..2 {
            assert_eq!(
                stack
                    .send(
                        Method::Post,
                        "/api/v1/activity/scrobble",
                        &[],
                        &json_hdr,
                        payload.as_bytes()
                    )
                    .status,
                204
            );
        }
        let (st, sync) = stack.json(
            Method::Get,
            "/api/v1/sync",
            &[("activity_since", "0")],
            &auth,
            &[],
        );
        assert_eq!(st, 200);
        assert_eq!(
            sync.pointer("/activity/track_plays/0/play_count").unwrap(),
            1
        );
    } else {
        let (st, err) = stack.json(
            Method::Get,
            "/api/v1/sync",
            &[("activity_since", "0")],
            &auth,
            &[],
        );
        assert_eq!(st, 501);
        assert_eq!(err.pointer("/error/code").unwrap(), "api.unavailable");
    }

    if has_playlists {
        let create_body = format!(r#"{{"name":"Road Trip","track_ids":["{track_id}"]}}"#);
        let (st, created) = stack.json(
            Method::Post,
            "/api/v1/playlists",
            &[],
            &json_hdr,
            create_body.as_bytes(),
        );
        assert_eq!(st, 201);
        let pl_id = created.pointer("/id").unwrap().as_str().unwrap().to_owned();
        let updated_ms = created.pointer("/updated_at_ms").unwrap().as_u64().unwrap();

        let stale = format!(
            r#"{{"name":"Overwritten","expected_updated_at_ms":{}}}"#,
            updated_ms - 1
        );
        let (st, err) = stack.json(
            Method::Patch,
            &format!("/api/v1/playlists/{pl_id}"),
            &[],
            &json_hdr,
            stale.as_bytes(),
        );
        assert_eq!(st, 409);
        assert_eq!(err.pointer("/error/code").unwrap(), "playlists.conflict");

        let (st, fetched) = stack.json(
            Method::Get,
            &format!("/api/v1/playlists/{pl_id}"),
            &[],
            &auth,
            &[],
        );
        assert_eq!(st, 200);
        assert_eq!(fetched.pointer("/playlist/name").unwrap(), "Road Trip");

        let fresh = format!(r#"{{"name":"Night Drive","expected_updated_at_ms":{updated_ms}}}"#);
        let (st, updated) = stack.json(
            Method::Patch,
            &format!("/api/v1/playlists/{pl_id}"),
            &[],
            &json_hdr,
            fresh.as_bytes(),
        );
        assert_eq!(st, 200);
        assert_eq!(updated.pointer("/name").unwrap(), "Night Drive");
    } else {
        let (st, err) = stack.json(Method::Get, "/api/v1/playlists", &[], &auth, &[]);
        assert_eq!(st, 501);
        assert_eq!(err.pointer("/error/code").unwrap(), "api.unavailable");
    }
}

pub(crate) fn playlist_artwork_cache(stack: &ApiStack, key: &str, track_id: &str) {
    let json_hdr = [("x-timbre-key", key), ("content-type", "application/json")];
    let body = format!(r#"{{"name":"Art Check","track_ids":["{track_id}"]}}"#);
    let (st, created) = stack.json(
        Method::Post,
        "/api/v1/playlists",
        &[],
        &json_hdr,
        body.as_bytes(),
    );
    assert_eq!(st, 201);
    let pl_id = created.pointer("/id").unwrap().as_str().unwrap();
    let art = stack.send(
        Method::Get,
        &format!("/api/v1/artwork/pl-{pl_id}"),
        &[],
        &[("x-timbre-key", key)],
        &[],
    );
    assert_eq!(art.status, 200);
    assert_eq!(
        art.header("cache-control"),
        Some(b"private, max-age=300, must-revalidate".as_slice())
    );
}

pub(crate) fn logout_revocation(stack: &ApiStack, alice_key: &str, bob_key: &str) {
    let (st, out) = stack.json(
        Method::Post,
        "/api/v1/auth/logout",
        &[],
        &[("x-timbre-key", alice_key)],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(out.pointer("/revoked").unwrap(), true);
    let (st, denied) = stack.json(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("x-timbre-key", alice_key)],
        &[],
    );
    assert_eq!(st, 401);
    assert_eq!(denied.pointer("/error/code").unwrap(), "api.unauthorized");

    let (st, bob_me) = stack.json(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("x-timbre-key", bob_key)],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(bob_me.pointer("/user").unwrap(), "bob");
}
