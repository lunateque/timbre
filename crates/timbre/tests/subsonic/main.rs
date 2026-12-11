//! Full-stack OpenSubsonic and legacy Subsonic integration tests, including
//! live removability tolerance assertions when `cargo xtask removability`
//! leaves any single module out of the build.

mod checks;
mod clients;
mod harness;
mod profile;
mod security;

use harness::FullStack;
use timbre_edge_subsonic::SubsonicXml;
use timbre_kernel::Ctx;
use timbre_kernel::activity::Activity;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::directory::Directory;
use timbre_kernel::folders::Folders;
use timbre_kernel::http::Method;
use timbre_kernel::media::Media;
use timbre_kernel::playlists::Playlists;
use timbre_kernel::radio::Radio;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "walks one live scanned library end to end across all enabled modules"
)]
fn full_stack_opensubsonic_and_removability_tolerance() {
    let stack = FullStack::new("full");
    let ctx = Ctx::root(&stack.kernel);

    let has_subsonic = stack.has_route(Method::Get, "/rest/ping");
    let has_legacy = ctx.ports().get::<dyn SubsonicXml>().is_some();
    let has_catalog = ctx.ports().get::<dyn Catalog>().is_some();
    let has_folders = ctx.ports().get::<dyn Folders>().is_some();
    let has_activity = ctx.ports().get::<dyn Activity>().is_some();
    let has_playlists = ctx.ports().get::<dyn Playlists>().is_some();
    let has_media = ctx.ports().get::<dyn Media>().is_some();
    let has_dir = ctx.ports().get::<dyn Directory>().is_some();

    if !has_subsonic {
        // `subsonic` removed: verify `subsonic_legacy` registers and serves XML cleanly.
        if has_legacy {
            assert!(stack.has_route(Method::Get, "/rest/search2"));
            if has_dir && let Some(key) = stack.api_key.as_deref() {
                let xml = stack.send_raw(
                    Method::Get,
                    "/rest/search2",
                    &[("u", "alice"), ("p", key), ("query", "")],
                    &[],
                    vec![],
                );
                assert_eq!(xml.status, 200);
                assert_eq!(
                    xml.header("content-type"),
                    Some(b"application/xml; charset=utf-8".as_slice())
                );
                let text = String::from_utf8(xml.body.as_bytes().unwrap().to_vec()).unwrap();
                assert!(text.contains("<subsonic-response"));
            }
        }
        return;
    }

    // Public capability discovery works even without `auth`.
    let ext = stack.json("/rest/getOpenSubsonicExtensions", &[]);
    assert_eq!(ext["subsonic-response"]["status"], "ok");
    let ext_names: Vec<&str> = ext["subsonic-response"]["openSubsonicExtensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(ext_names.contains(&"apiKeyAuthentication"), has_dir);
    assert_eq!(ext_names.contains(&"songLyrics"), has_catalog);
    assert_eq!(ext_names.contains(&"transcoding"), has_media && has_catalog);
    assert_eq!(ext_names.contains(&"indexBasedQueue"), has_activity);

    if !has_dir || stack.api_key.is_none() {
        // Without `auth`, apiKey auth returns 42 (unsupported).
        let res = stack.json("/rest/ping", &[("apiKey", "any_key")]);
        assert_eq!(res["subsonic-response"]["error"]["code"], 42);
        return;
    }

    let key = stack.api_key.as_deref().unwrap();
    assert_eq!(
        stack.authed_json("/rest/ping", &[])["subsonic-response"]["status"],
        "ok"
    );
    assert_eq!(
        stack.authed_json("/rest/tokenInfo", &[])["subsonic-response"]["tokenInfo"]["username"],
        "alice"
    );
    assert_eq!(
        stack.authed_json("/rest/getLicense", &[])["subsonic-response"]["license"]["valid"],
        true
    );
    assert_eq!(
        stack.authed_json("/rest/getUser", &[])["subsonic-response"]["user"]["adminRole"],
        true
    );

    // Internet radio answers like a server without radio once `radio` is removed.
    let stations = stack.authed_json("/rest/getInternetRadioStations", &[]);
    if ctx.ports().get::<dyn Radio>().is_some() {
        assert_eq!(
            stations["subsonic-response"]["internetRadioStations"]["internetRadioStation"],
            timbre_edge_subsonic::serde_json::json!([])
        );
    } else {
        assert_eq!(stations["subsonic-response"]["error"]["code"], 0);
        assert_eq!(
            stations["subsonic-response"]["error"]["message"],
            "not available on this server"
        );
    }

    // Tolerance when `subsonic_legacy` is absent vs present.
    checks::check_legacy(&stack, key, has_legacy, has_catalog);

    // Folders tolerance vs full browse.
    if !has_folders {
        assert_eq!(
            stack.authed_json("/rest/getMusicFolders", &[])["subsonic-response"]["musicFolders"]
                ["musicFolder"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            stack.authed_json("/rest/getIndexes", &[])["subsonic-response"]["error"]["message"],
            "not available on this server"
        );
    } else if has_catalog {
        let idx = stack.authed_json("/rest/getIndexes", &[]);
        let dir_id = idx["subsonic-response"]["indexes"]["index"][0]["artist"][0]["id"]
            .as_str()
            .unwrap();
        let dir = stack.authed_json("/rest/getMusicDirectory", &[("id", dir_id)]);
        assert_ne!(
            dir["subsonic-response"]["directory"]["child"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        // Folder browsers ask artist and album info for the folder they open
        // and show a modal error if it fails.
        for (method, key) in [
            ("/rest/getArtistInfo", "artistInfo"),
            ("/rest/getAlbumInfo", "albumInfo"),
        ] {
            let info = stack.authed_json(method, &[("id", dir_id)]);
            assert_eq!(info["subsonic-response"]["status"], "ok", "{method}");
            assert!(info["subsonic-response"][key].is_object(), "{method}");
        }
        let missing = stack.authed_json("/rest/getArtistInfo", &[("id", "fd-999999")]);
        assert_eq!(missing["subsonic-response"]["error"]["code"], 70);
        // A folder's art is its first track's art.
        let key = stack.api_key.as_deref().unwrap();
        let art = stack.send_raw(
            Method::Get,
            "/rest/getCoverArt",
            &[("apiKey", key), ("id", dir_id)],
            &[],
            Vec::new(),
        );
        assert_eq!(art.status, 200);
        assert_eq!(art.header("content-type"), Some(b"image/png".as_slice()));
    }

    if !has_catalog {
        assert_eq!(
            stack.authed_json("/rest/getArtists", &[])["subsonic-response"]["error"]["message"],
            "not available on this server"
        );
        return;
    }

    // Catalog endpoints.
    let s3 = stack.authed_json("/rest/search3", &[("query", "")]);
    let track_id = s3["subsonic-response"]["searchResult3"]["song"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let album_id = s3["subsonic-response"]["searchResult3"]["album"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let album = stack.authed_json("/rest/getAlbum", &[("id", &album_id)]);
    let cover_art = album["subsonic-response"]["album"]["coverArt"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        stack.authed_json("/rest/getSong", &[("id", &track_id)])["subsonic-response"]["song"]["id"],
        track_id
    );
    assert_eq!(
        stack.authed_json("/rest/getRandomSongs", &[("size", "5")])["subsonic-response"]
            ["randomSongs"]["song"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let lyrics = stack.authed_json("/rest/getLyricsBySongId", &[("id", &track_id)]);
    assert_eq!(
        lyrics["subsonic-response"]["lyricsList"]["structuredLyrics"][0]["line"][0]["value"],
        "Hello world"
    );

    // Cover art 200 + 304 ETag round trip.
    let art_resp = stack.send_raw(
        Method::Get,
        "/rest/getCoverArt",
        &[("apiKey", key), ("id", &cover_art)],
        &[],
        Vec::new(),
    );
    assert_eq!(art_resp.status, 200);
    let etag = std::str::from_utf8(art_resp.header("etag").unwrap())
        .unwrap()
        .to_owned();
    let art_304 = stack.send_raw(
        Method::Get,
        "/rest/getCoverArt",
        &[("apiKey", key), ("id", &cover_art)],
        &[("if-none-match", &etag)],
        Vec::new(),
    );
    assert_eq!(art_304.status, 304);

    // Activity endpoints vs tolerance.
    if has_activity {
        assert_eq!(
            stack.authed_json("/rest/star", &[("id", &track_id)])["subsonic-response"]["status"],
            "ok"
        );
        assert_eq!(
            stack.authed_json("/rest/setRating", &[("id", &track_id), ("rating", "5")])["subsonic-response"]
                ["status"],
            "ok"
        );
        assert_eq!(
            stack.authed_json(
                "/rest/scrobble",
                &[("id", &track_id), ("submission", "false")]
            )["subsonic-response"]["status"],
            "ok"
        );
        assert_eq!(
            stack.authed_json("/rest/getNowPlaying", &[])["subsonic-response"]["nowPlaying"]
                ["entry"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            stack.authed_json(
                "/rest/savePlayQueueByIndex",
                &[
                    ("id", &track_id),
                    ("currentIndex", "0"),
                    ("position", "1500")
                ]
            )["subsonic-response"]["status"],
            "ok"
        );
        assert_eq!(
            stack.authed_json("/rest/getPlayQueueByIndex", &[])["subsonic-response"]["playQueueByIndex"]
                ["position"],
            1500
        );
        assert_eq!(
            stack.authed_json(
                "/rest/createBookmark",
                &[("id", &track_id), ("position", "500"), ("comment", "drop")]
            )["subsonic-response"]["status"],
            "ok"
        );
        assert_eq!(
            stack.authed_json("/rest/getBookmarks", &[])["subsonic-response"]["bookmarks"]
                ["bookmark"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            stack.authed_json("/rest/deleteBookmark", &[("id", &track_id)])["subsonic-response"]["status"],
            "ok"
        );
    } else {
        assert_eq!(
            stack.authed_json("/rest/star", &[("id", &track_id)])["subsonic-response"]["error"]["message"],
            "not available on this server"
        );
        assert_eq!(
            stack.authed_json("/rest/getStarred2", &[])["subsonic-response"]["starred2"]["song"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    // Playlists vs tolerance.
    if has_playlists {
        let created = stack.authed_json(
            "/rest/createPlaylist",
            &[("name", "Favorites"), ("songId", &track_id)],
        );
        let pl_id = created["subsonic-response"]["playlist"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            stack.authed_json("/rest/getPlaylist", &[("id", &pl_id)])["subsonic-response"]
                ["playlist"]["entry"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            stack.authed_json(
                "/rest/updatePlaylist",
                &[
                    ("playlistId", &pl_id),
                    ("name", "Renamed"),
                    ("public", "true")
                ]
            )["subsonic-response"]["status"],
            "ok"
        );
        assert_eq!(
            stack.authed_json("/rest/deletePlaylist", &[("id", &pl_id)])["subsonic-response"]["status"],
            "ok"
        );
    } else {
        assert_eq!(
            stack.authed_json("/rest/getPlaylists", &[])["subsonic-response"]["error"]["message"],
            "not available on this server"
        );
    }

    // Stream, Range 206, transcode, download vs tolerance.
    checks::check_media(&stack, key, &track_id, has_media);

    // Cross-user IDOR, startScan RBAC, FTS5 NUL, coverArt size bounds, entity-ID setRating, auth_guard legacy lockout.
    if let Some(bob_key) = stack.bob_key.as_deref() {
        security::check_security_contracts(&stack, key, bob_key, &track_id, &album_id);
    }
}
