//! Behavioral tests for activity (scrobble dedup, favorites, ratings, play
//! queue, bookmarks) and playlist CRUD + optimistic concurrency.

mod support;

use support::{Features, Harness};
use timbre_kernel::http::Method;

#[test]
fn activity_scrobble_dedup_favorites_and_ratings() {
    let h = Harness::new(Features::default(), "");
    let json_hdr = [
        ("x-timbre-key", "alice_key"),
        ("content-type", "application/json"),
    ];
    let auth = [("x-timbre-key", "alice_key")];

    let body = br#"{"track_id":"tr1","played_at_ms":1700000000000,"op_id":"op-1"}"#;
    for _ in 0..2 {
        assert_eq!(
            h.send(
                Method::Post,
                "/api/v1/activity/scrobble",
                &[],
                &json_hdr,
                body,
                false
            )
            .status,
            204
        );
    }
    assert_eq!(*h.activity.plays.lock().unwrap(), 1);

    assert_eq!(
        h.send(
            Method::Put,
            "/api/v1/favorites/album/al1",
            &[],
            &auth,
            &[],
            false
        )
        .status,
        204
    );
    let (st, starred) = h.json(
        Method::Get,
        "/api/v1/albums",
        &[("starred", "true")],
        &auth,
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(starred["items"][0]["id"], "al1");

    let (st, bad_rate) = h.json(
        Method::Put,
        "/api/v1/ratings/track/tr1",
        &[],
        &json_hdr,
        br#"{"rating":0}"#,
    );
    assert_eq!(st, 400);
    assert_eq!(bad_rate["error"]["code"], "api.invalid_param");
    assert_eq!(
        h.send(
            Method::Put,
            "/api/v1/ratings/track/tr1",
            &[],
            &json_hdr,
            br#"{"rating":5}"#,
            false,
        )
        .status,
        204
    );
    assert_eq!(
        h.send(
            Method::Delete,
            "/api/v1/ratings/track/tr1",
            &[],
            &auth,
            &[],
            false
        )
        .status,
        204
    );
    assert!(h.activity.ratings.lock().unwrap().is_empty());
}

#[test]
fn activity_play_queue_and_bookmarks_round_trip() {
    let h = Harness::new(Features::default(), "");
    let json_hdr = [
        ("x-timbre-key", "alice_key"),
        ("content-type", "application/json"),
    ];
    let auth = [("x-timbre-key", "alice_key")];

    assert_eq!(
        h.send(
            Method::Put,
            "/api/v1/play-queue",
            &[],
            &json_hdr,
            br#"{"track_ids":["tr1"],"current_index":0,"position_ms":4200}"#,
            false,
        )
        .status,
        204
    );
    let (st, q) = h.json(Method::Get, "/api/v1/play-queue", &[], &auth, &[]);
    assert_eq!(st, 200);
    assert_eq!(q["queue"]["position_ms"], 4200);
    assert_eq!(
        h.send(Method::Delete, "/api/v1/play-queue", &[], &auth, &[], false)
            .status,
        204
    );
    let (st, q_empty) = h.json(Method::Get, "/api/v1/play-queue", &[], &auth, &[]);
    assert_eq!(st, 200);
    assert!(q_empty["queue"].is_null());

    assert_eq!(
        h.send(
            Method::Put,
            "/api/v1/bookmarks/tr1",
            &[],
            &json_hdr,
            br#"{"position_ms":9900,"comment":"bridge"}"#,
            false,
        )
        .status,
        204
    );
    let (st, bm) = h.json(Method::Get, "/api/v1/bookmarks", &[], &auth, &[]);
    assert_eq!(st, 200);
    assert_eq!(bm["items"][0]["comment"], "bridge");
    assert_eq!(
        h.send(
            Method::Delete,
            "/api/v1/bookmarks/tr1",
            &[],
            &auth,
            &[],
            false
        )
        .status,
        204
    );
}

#[test]
fn playlists_crud_patch_nullable_comment_and_optimistic_concurrency() {
    let h = Harness::new(Features::default(), "");
    let json_hdr = [
        ("x-timbre-key", "alice_key"),
        ("content-type", "application/json"),
    ];
    let auth = [("x-timbre-key", "alice_key")];

    let (st, created) = h.json(
        Method::Post,
        "/api/v1/playlists",
        &[],
        &json_hdr,
        br#"{"name":"Mix","comment":"v1","public":false,"track_ids":["tr1"]}"#,
    );
    assert_eq!(st, 201);
    let pl_id = created["id"].as_str().unwrap().to_owned();
    let updated_ms = created["updated_at_ms"].as_u64().unwrap();

    let stale_body = format!(
        r#"{{"name":"Bad","expected_updated_at_ms":{}}}"#,
        updated_ms - 1
    );
    let (st, conflict) = h.json(
        Method::Patch,
        &format!("/api/v1/playlists/{pl_id}"),
        &[],
        &json_hdr,
        stale_body.as_bytes(),
    );
    assert_eq!(st, 409);
    assert_eq!(conflict["error"]["code"], "playlists.conflict");

    let ok_body = format!(r#"{{"name":"Mix 2","expected_updated_at_ms":{updated_ms}}}"#);
    let (st, patched) = h.json(
        Method::Patch,
        &format!("/api/v1/playlists/{pl_id}"),
        &[],
        &json_hdr,
        ok_body.as_bytes(),
    );
    assert_eq!(st, 200);
    assert_eq!(patched["name"], "Mix 2");
    assert_eq!(patched["comment"], "v1");

    let (st, cleared) = h.json(
        Method::Patch,
        &format!("/api/v1/playlists/{pl_id}"),
        &[],
        &json_hdr,
        br#"{"comment":null}"#,
    );
    assert_eq!(st, 200);
    assert!(cleared["comment"].is_null());

    // `replace_track_ids` is mutually exclusive with `add_track_ids` and `remove_indices`.
    for bad_patch in [
        br#"{"replace_track_ids":["tr1"],"add_track_ids":["tr1"]}"#.as_slice(),
        br#"{"replace_track_ids":["tr1"],"remove_indices":[0]}"#.as_slice(),
    ] {
        let (st, err) = h.json(
            Method::Patch,
            &format!("/api/v1/playlists/{pl_id}"),
            &[],
            &json_hdr,
            bad_patch,
        );
        assert_eq!(st, 400);
        assert_eq!(err["error"]["code"], "api.invalid_param");
    }

    assert_eq!(
        h.send(
            Method::Delete,
            &format!("/api/v1/playlists/{pl_id}"),
            &[],
            &auth,
            &[],
            false
        )
        .status,
        204
    );
}
