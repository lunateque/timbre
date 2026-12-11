//! OpenSubsonic bridge over the real provider fixture: live `search3`,
//! remote songs, lyrics, streams and covers, and the off-by-default switches.

use crate::harness::{FedStack, fixture_pattern_byte};
use crate::link_alice;
use std::time::{Duration, Instant};
use timbre_edge_api::serde_json::Value;
use timbre_edge_runtime::TokioRuntime;
use timbre_kernel::Ctx;
use timbre_kernel::http::{Method, Response};

const LIVE: &str = "[subsonic]\nfederated = true\nlive_search = true\n";

pub(crate) async fn rest(
    stack: &FedStack,
    key: &str,
    path: &str,
    params: &[(&str, &str)],
) -> Value {
    let resp = rest_raw(stack, key, path, params).await;
    assert_eq!(resp.status, 200, "{path}");
    let body: Value =
        timbre_edge_api::serde_json::from_slice(resp.body.as_bytes().unwrap()).unwrap();
    at(&body, "/subsonic-response").clone()
}

pub(crate) async fn rest_raw(
    stack: &FedStack,
    key: &str,
    path: &str,
    params: &[(&str, &str)],
) -> Response {
    let mut query = vec![
        ("apiKey", key),
        ("f", "json"),
        ("c", "bridge"),
        ("v", "1.16.1"),
    ];
    query.extend_from_slice(params);
    stack.send(Method::Get, path, &query, &[], &[]).await
}

pub(crate) fn at<'a>(value: &'a Value, path: &str) -> &'a Value {
    value.pointer(path).unwrap_or(&Value::Null)
}

pub(crate) fn ids(list: &Value) -> Vec<String> {
    list.as_array().map_or_default(|items| {
        items
            .iter()
            .map(|item| at(item, "/id").as_str().unwrap().to_owned())
            .collect()
    })
}

async fn songs(stack: &FedStack, key: &str, params: &[(&str, &str)]) -> Vec<String> {
    let found = rest(stack, key, "/rest/search3", params).await;
    assert_eq!(at(&found, "/status"), "ok", "{found}");
    ids(at(&found, "/searchResult3/song"))
}

pub(crate) async fn pause(stack: &FedStack, ms: u64) {
    let _ = Ctx::root(&stack.kernel)
        .blocking(move || std::thread::sleep(Duration::from_millis(ms)))
        .await;
}

#[test]
fn subsonic_live_search_merges_remote_songs_and_keeps_sync_queries_local() {
    TokioRuntime::block_on(async {
        let stack = FedStack::with("bridge-live", LIVE, &["stall"]).await;
        let alice = stack.alice_key.as_str();
        link_alice(&stack, alice).await;
        let tone = format!("tr-{}", stack.local_track_id);

        let started = Instant::now();
        let synced = songs(&stack, alice, &[("query", ""), ("songCount", "500")]).await;
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(synced.len(), 2, "{synced:?}");
        assert!(synced.iter().all(|id| id.starts_with("tr-")), "{synced:?}");
        let blank = songs(&stack, alice, &[("query", "  ")]).await;
        assert!(blank.iter().all(|id| id.starts_with("tr-")), "{blank:?}");

        let live = songs(&stack, alice, &[("query", "tone")]).await;
        assert_eq!(live, [tone.as_str(), "fixture~t1", "fixture~t2"]);
        let window = |count: &'static str, offset: &'static str| {
            [
                ("query", "tone"),
                ("songCount", count),
                ("songOffset", offset),
            ]
        };
        assert_eq!(
            songs(&stack, alice, &window("1", "0")).await,
            [tone.as_str()]
        );
        assert_eq!(
            songs(&stack, alice, &window("1", "1")).await,
            ["fixture~t1"]
        );
        assert_eq!(
            songs(&stack, alice, &window("1", "2")).await,
            ["fixture~t2"]
        );

        remote_song_lyrics_and_star(&stack, alice).await;
        remote_stream_and_cover(&stack, alice).await;

        // The fixture holds a `stall` search for a minute; the budget cuts it.
        let started = Instant::now();
        let stalled = songs(&stack, alice, &[("query", "stall")]).await;
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_millis(2_500), "{elapsed:?}");
        assert_eq!(stalled.len(), 1, "{stalled:?}");
        assert!(stalled.iter().all(|id| id.starts_with("tr-")));
    })
    .unwrap();
}

async fn remote_song_lyrics_and_star(stack: &FedStack, alice: &str) {
    let song = rest(stack, alice, "/rest/getSong", &[("id", "fixture~t1")]).await;
    assert_eq!(at(&song, "/song/title"), "Fixture Track One");
    assert_eq!(at(&song, "/song/artist"), "Fixture Artist, Fixture Guest");

    let lyrics = rest(
        stack,
        alice,
        "/rest/getLyricsBySongId",
        &[("id", "fixture~t1")],
    )
    .await;
    let synced = at(&lyrics, "/lyricsList/structuredLyrics/0");
    assert_eq!(at(synced, "/synced"), true);
    assert_eq!(at(synced, "/lang"), "en");
    assert_eq!(at(synced, "/displayTitle"), "Fixture Track One");
    assert_eq!(
        at(synced, "/displayArtist"),
        "Fixture Artist, Fixture Guest"
    );
    assert_eq!(at(synced, "/line/0/start"), 0);
    assert_eq!(at(synced, "/line/0/value"), "Fixture line one");
    assert_eq!(at(synced, "/line/1/start"), 12_500);
    assert_eq!(at(synced, "/line/1/value"), "Fixture line two");

    let starred = rest(stack, alice, "/rest/star", &[("id", "fixture~t1")]).await;
    assert_eq!(at(&starred, "/status"), "ok", "{starred}");
    let listed = rest(stack, alice, "/rest/getStarred2", &[]).await;
    assert_eq!(ids(at(&listed, "/starred2/song")), ["fixture~t1"]);
}

async fn remote_stream_and_cover(stack: &FedStack, alice: &str) {
    let bytes = rest_raw(stack, alice, "/rest/stream", &[("id", "fixture~t1")]).await;
    assert_eq!(bytes.status, 200);
    let body = FedStack::drain(bytes.body).await;
    assert_eq!(body.len(), 655_360);
    let expected: Vec<u8> = (0..64).map(fixture_pattern_byte).collect();
    assert_eq!(body.get(..64), Some(expected.as_slice()));

    let seek = [("id", "fixture~t2"), ("timeOffset", "5")];
    let timed = rest_raw(stack, alice, "/rest/stream", &seek).await;
    assert_eq!(timed.status, 200);
    assert_eq!(timed.header("x-timbre-start-ms"), Some(b"5000".as_slice()));
    assert_ne!(FedStack::drain(timed.body).await, [] as [u8; 0]);

    let found = rest(stack, alice, "/rest/search3", &[("query", "tone")]).await;
    let art = at(&found, "/searchResult3/song/1/coverArt")
        .as_str()
        .unwrap()
        .to_owned();
    assert!(art.starts_with("pa~"), "{art}");
    let cover = rest_raw(stack, alice, "/rest/getCoverArt", &[("id", &art)]).await;
    assert_eq!(cover.status, 200);
    assert_eq!(cover.header("content-type"), Some(b"image/jpeg".as_slice()));
    assert!(cover.body.as_bytes().unwrap().starts_with(&[0xFF, 0xD8]));
}

#[test]
fn subsonic_stays_local_and_the_mirror_stays_off_without_opt_in() {
    TokioRuntime::block_on(async {
        let stack = FedStack::with("bridge-off", "[mirror]\npoll_secs = 1\n", &[]).await;
        let alice = stack.alice_key.as_str();
        link_alice(&stack, alice).await;

        let found = songs(&stack, alice, &[("query", "tone")]).await;
        assert_eq!(found, [format!("tr-{}", stack.local_track_id)]);
        let stream = rest(&stack, alice, "/rest/stream", &[("id", "fixture~t1")]).await;
        assert_eq!(at(&stream, "/status"), "failed");
        assert_eq!(at(&stream, "/error/code"), 70);

        // Three mirror polls would have run by now had the mirror been on.
        pause(&stack, 3_000).await;
        let lists = rest(&stack, alice, "/rest/getPlaylists", &[]).await;
        assert_eq!(ids(at(&lists, "/playlists/playlist")), [] as [&str; 0]);
    })
    .unwrap();
}
