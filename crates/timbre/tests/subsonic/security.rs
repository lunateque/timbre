//! Full-stack HTTP-layer security proving tests: cross-user playlist & cover
//! art IDOR, non-admin `startScan`, colliding entity-ID `setRating`, FTS5 NUL &
//! metacharacters, `getCoverArt` size bounds, and `auth_guard` legacy lockout.

#![expect(
    clippy::unwrap_used,
    reason = "security proving assertions must fail the test loudly"
)]

use crate::harness::{FullStack, hex_encode};
use timbre_edge_subsonic::SubsonicXml;
use timbre_kernel::Ctx;
use timbre_kernel::activity::Activity;
use timbre_kernel::artwork::Artwork;
use timbre_kernel::http::Method;
use timbre_kernel::playlists::Playlists;

pub(crate) fn check_security_contracts(
    stack: &FullStack,
    alice_key: &str,
    bob_key: &str,
    track_id: &str,
    album_id: &str,
) {
    let ctx = Ctx::root(&stack.kernel);
    let has_playlists = ctx.ports().get::<dyn Playlists>().is_some();
    let has_activity = ctx.ports().get::<dyn Activity>().is_some();
    let has_legacy = ctx.ports().get::<dyn SubsonicXml>().is_some();

    assert!(track_id.starts_with("tr-"), "track id: {track_id}");
    assert!(album_id.starts_with("al-"), "album id: {album_id}");

    // Non-admin user (`bob`, holding only `subsonic.listen`) is denied `startScan`.
    assert_eq!(
        stack
            .authed_json_as(bob_key, "/rest/startScan", &[])
            .pointer("/subsonic-response/error/code")
            .unwrap(),
        50
    );

    // Search with NUL byte and FTS5 metacharacters succeeds cleanly (never 500).
    for query in ["a\0b", "\"OR*NEAR()", "track*\"("] {
        assert_eq!(
            stack
                .authed_json("/rest/search3", &[("query", query)])
                .pointer("/subsonic-response/status")
                .unwrap(),
            "ok"
        );
    }

    // `getCoverArt` rejects `size=0` with error 10 and serves an oversized
    // request as the 2048 thumbnail.
    let resp = stack.authed_json("/rest/getCoverArt", &[("id", album_id), ("size", "0")]);
    assert_eq!(resp.pointer("/subsonic-response/error/code").unwrap(), 10);
    if ctx.ports().get::<dyn Artwork>().is_some() {
        let art = |size: &str| {
            let resp = stack.send_raw(
                Method::Get,
                "/rest/getCoverArt",
                &[("apiKey", alice_key), ("id", album_id), ("size", size)],
                &[],
                Vec::new(),
            );
            assert_eq!(resp.status, 200, "size={size}");
            assert_eq!(resp.header("content-type"), Some(b"image/jpeg".as_slice()));
            resp.body.as_bytes().unwrap().to_vec()
        };
        assert_eq!(art("8192"), art("2048"));
    }

    // `setRating` distinguishes colliding numeric IDs (`al-1` vs `tr-1`).
    if has_activity {
        assert_eq!(
            stack
                .authed_json("/rest/setRating", &[("id", album_id), ("rating", "4")])
                .pointer("/subsonic-response/status")
                .unwrap(),
            "ok"
        );
        assert_eq!(
            stack
                .authed_json("/rest/getAlbum", &[("id", album_id)])
                .pointer("/subsonic-response/album/userRating")
                .unwrap(),
            4
        );
    }

    if has_playlists {
        check_playlist_idor(stack, alice_key, bob_key, track_id);
    }
    if has_legacy {
        check_legacy_lockout(stack);
    }
}

fn check_playlist_idor(stack: &FullStack, alice_key: &str, bob_key: &str, track_id: &str) {
    let created = stack.authed_json_as(
        alice_key,
        "/rest/createPlaylist",
        &[("name", "AliceSecret"), ("songId", track_id)],
    );
    let pl_id = created
        .pointer("/subsonic-response/playlist/id")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();

    assert_eq!(
        stack
            .authed_json_as(bob_key, "/rest/getPlaylists", &[("username", "alice")])
            .pointer("/subsonic-response/playlists/playlist")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );
    for (path, params) in [
        ("/rest/getPlaylist", vec![("id", pl_id.as_str())]),
        (
            "/rest/createPlaylist",
            vec![("playlistId", pl_id.as_str()), ("name", "Hijack")],
        ),
        (
            "/rest/updatePlaylist",
            vec![("playlistId", pl_id.as_str()), ("name", "Hijack")],
        ),
        ("/rest/deletePlaylist", vec![("id", pl_id.as_str())]),
    ] {
        assert_eq!(
            stack
                .authed_json_as(bob_key, path, &params)
                .pointer("/subsonic-response/error/code")
                .unwrap(),
            70
        );
    }
    let pl_art = format!("pl-{pl_id}");
    assert_eq!(
        stack
            .authed_json_as(bob_key, "/rest/getCoverArt", &[("id", &pl_art)])
            .pointer("/subsonic-response/error/code")
            .unwrap(),
        70
    );
    let _ = stack.authed_json_as(alice_key, "/rest/deletePlaylist", &[("id", &pl_id)]);
}

fn check_legacy_lockout(stack: &FullStack) {
    let mut saw_429 = false;
    let bad_md5 = hex_encode(&[0x11; 16]);
    for i in 0..25 {
        let resp = if i % 2 == 0 {
            stack.send_raw(
                Method::Get,
                "/rest/ping",
                &[("u", "bob"), ("p", "wrong-secret"), ("f", "json")],
                &[],
                vec![],
            )
        } else {
            stack.send_raw(
                Method::Get,
                "/rest/ping",
                &[("u", "bob"), ("t", &bad_md5), ("s", "salt"), ("f", "json")],
                &[],
                vec![],
            )
        };
        if resp.status == 429 {
            saw_429 = true;
            break;
        }
    }
    if Ctx::root(&stack.kernel).has_throttle() {
        assert!(saw_429, "auth_guard must throttle repeated legacy failures");
    }
}
