//! End-to-end internet radio: one shared upstream from a loopback ICY
//! server stand-in for every listener, metadata stripped, limits, playlists, and the
//! station endpoints of `/api/v1` and OpenSubsonic.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "integration assertions must fail loudly"
)]

mod harness;
mod upstream;

use harness::{Stack, read_at_least};
use std::sync::atomic::Ordering;
use std::time::Duration;
use timbre_edge_api::serde_json::{Value, json};
use timbre_edge_runtime::TokioRuntime;
use timbre_kernel::http::{Body, Method};
use upstream::{FLAKY_BYTES, FakeStation, TITLE, audio_byte};

const LIMITS: &str = "max_active_stations = 1\nmax_listeners_per_station = 2\nlinger_ms = 200";

fn expected(start: u64, len: usize) -> Vec<u8> {
    (start..start + u64::try_from(len).unwrap())
        .map(audio_byte)
        .collect()
}

async fn create(stack: &Stack, name: &str, url: &str) -> String {
    let (status, body) = stack
        .json(
            Method::Post,
            "/api/v1/radio/stations",
            &stack.alice,
            Some(json!({ "name": name, "stream_url": url })),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    body["id"].as_str().unwrap().to_owned()
}

fn rest_json(resp: &timbre_kernel::http::Response) -> Value {
    timbre_edge_api::serde_json::from_slice(resp.body.as_bytes().unwrap()).unwrap()
}

fn error_code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap()
}

async fn listen(stack: &Stack, id: &str) -> Body {
    let resp = stack
        .send(
            Method::Get,
            &format!("/api/v1/radio/stations/{id}/stream"),
            &[],
            &stack.bob,
            &[],
        )
        .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("content-type"), Some(b"audio/mpeg".as_slice()));
    assert_eq!(resp.header("content-length"), None);
    resp.body
}

async fn refused(stack: &Stack, id: &str) -> (u16, Value) {
    stack
        .json(
            Method::Get,
            &format!("/api/v1/radio/stations/{id}/stream"),
            &stack.bob,
            None,
        )
        .await
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one upstream lifecycle walked from first listener to close"
)]
fn listeners_share_one_upstream_and_hear_only_audio() {
    TokioRuntime::block_on(async {
        let server = FakeStation::start();
        let stack = Stack::new("shared", server.port, LIMITS).await;
        let live = create(&stack, "Loopback", &server.url("/live")).await;

        let Body::Stream(mut first) = listen(&stack, &live).await else {
            panic!("a live stream body");
        };
        let head = stack
            .within(Duration::from_secs(10), read_at_least(&mut first, 8192))
            .await
            .unwrap();
        assert_eq!(head, expected(0, head.len()));

        let Body::Stream(mut second) = listen(&stack, &live).await else {
            panic!("a live stream body");
        };
        let joined = stack
            .within(Duration::from_secs(10), read_at_least(&mut second, 8192))
            .await
            .unwrap();
        let rest = stack
            .within(Duration::from_secs(10), read_at_least(&mut first, 65_536))
            .await
            .unwrap();
        let mut whole = head;
        whole.extend_from_slice(&rest);
        assert_eq!(whole, expected(0, whole.len()));
        // The test signal is nearly periodic, so a short prefix can match at
        // the wrong offset; look for the whole joined stretch.
        assert!(
            whole
                .windows(joined.len())
                .any(|window| window == joined.as_slice()),
            "the second listener hears a contiguous stretch of the same stream"
        );

        assert_eq!(server.counters.live_accepted.load(Ordering::SeqCst), 1);
        assert_eq!(server.counters.asked_for_metadata.load(Ordering::SeqCst), 1);

        let (status, now) = stack
            .json(
                Method::Get,
                &format!("/api/v1/radio/stations/{live}/now-playing"),
                &stack.bob,
                None,
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(
            now,
            json!({ "station": live, "title": TITLE, "live": true, "listeners": 2 })
        );

        let (status, body) = refused(&stack, &live).await;
        assert_eq!(
            (status, error_code(&body)),
            (503, "radio.too_many_listeners")
        );
        let other = create(&stack, "Other", &server.url("/station.pls")).await;
        let (status, body) = refused(&stack, &other).await;
        assert_eq!(
            (status, error_code(&body)),
            (503, "radio.too_many_stations")
        );

        drop(first);
        drop(second);
        let counters = &server.counters;
        assert!(
            stack
                .eventually(Duration::from_secs(10), || counters
                    .live_open
                    .load(Ordering::SeqCst)
                    == 0)
                .await,
            "the upstream closes after the last listener leaves"
        );
        let (_, now) = stack
            .json(
                Method::Get,
                &format!("/api/v1/radio/stations/{live}/now-playing"),
                &stack.bob,
                None,
            )
            .await;
        assert_eq!(now["live"], false);
        assert_eq!(now["listeners"], 0);

        // An M3U pointing at a PLS pointing at the stream resolves to it.
        let nested = create(&stack, "Nested", &server.url("/station.m3u")).await;
        let Body::Stream(mut third) = listen(&stack, &nested).await else {
            panic!("a live stream body");
        };
        let fresh = stack
            .within(Duration::from_secs(10), read_at_least(&mut third, 4096))
            .await
            .unwrap();
        assert_eq!(fresh, expected(0, fresh.len()));
        assert_eq!(server.counters.live_accepted.load(Ordering::SeqCst), 2);
        assert_eq!(server.counters.playlists.load(Ordering::SeqCst), 2);
        drop(third);
        assert!(
            stack
                .eventually(Duration::from_secs(10), || counters
                    .live_open
                    .load(Ordering::SeqCst)
                    == 0)
                .await
        );

        let hls = create(&stack, "Segmented", &server.url("/hls.m3u8")).await;
        let (status, body) = refused(&stack, &hls).await;
        assert_eq!(
            (status, error_code(&body)),
            (502, "radio.unsupported_stream")
        );
    })
    .unwrap();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "walks both protocols through one station lifecycle"
)]
fn stations_are_managed_by_admins_on_both_protocols() {
    TokioRuntime::block_on(async {
        let stack = Stack::new("crud", 9, LIMITS).await;
        let (alice, bob) = (stack.alice.clone(), stack.bob.clone());
        let station = json!({ "name": "Night", "stream_url": "https://radio.example/night" });

        let (status, body) = stack
            .json(
                Method::Post,
                "/api/v1/radio/stations",
                &bob,
                Some(station.clone()),
            )
            .await;
        assert_eq!((status, error_code(&body)), (403, "radio.forbidden"));
        let (status, body) = stack
            .json(
                Method::Post,
                "/api/v1/radio/stations",
                &alice,
                Some(json!({ "name": "Bad", "stream_url": "file:///etc/passwd" })),
            )
            .await;
        assert_eq!((status, error_code(&body)), (400, "radio.invalid_input"));

        let (status, created) = stack
            .json(
                Method::Post,
                "/api/v1/radio/stations",
                &alice,
                Some(station),
            )
            .await;
        assert_eq!(status, 201);
        assert_eq!(created["name"], "Night");
        assert_eq!(created["created_by"], "alice");
        assert_eq!(created["homepage_url"], Value::Null);
        let id = created["id"].as_str().unwrap().to_owned();
        let path = format!("/api/v1/radio/stations/{id}");

        let (status, changed) = stack
            .json(
                Method::Put,
                &path,
                &alice,
                Some(json!({
                    "name": "Night Owl",
                    "stream_url": "https://radio.example/owl",
                    "homepage_url": "https://radio.example/"
                })),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(changed["name"], "Night Owl");
        assert_eq!(changed["homepage_url"], "https://radio.example/");
        let (status, body) = stack
            .json(
                Method::Put,
                &path,
                &bob,
                Some(json!({ "name": "Mine", "stream_url": "https://radio.example/x" })),
            )
            .await;
        assert_eq!((status, error_code(&body)), (403, "radio.forbidden"));

        let created = stack
            .rest(
                "createInternetRadioStation",
                &alice,
                &[
                    ("name", "Alpha"),
                    ("streamUrl", "http://alpha.example:8000/live"),
                ],
            )
            .await;
        let created = rest_json(&created);
        assert_eq!(created["subsonic-response"]["status"], "ok");
        let denied = stack
            .rest(
                "createInternetRadioStation",
                &bob,
                &[("name", "Mine"), ("streamUrl", "http://mine.example/")],
            )
            .await;
        let denied = rest_json(&denied);
        assert_eq!(denied["subsonic-response"]["error"]["code"], 50);

        let listed = stack.rest("getInternetRadioStations", &bob, &[]).await;
        let listed = rest_json(&listed);
        let stations =
            &listed["subsonic-response"]["internetRadioStations"]["internetRadioStation"];
        let alpha = stations[0]["id"].as_str().unwrap().to_owned();
        assert_eq!(
            *stations,
            json!([
                { "id": alpha, "name": "Alpha", "streamUrl": "http://alpha.example:8000/live" },
                {
                    "id": id,
                    "name": "Night Owl",
                    "streamUrl": "https://radio.example/owl",
                    "homePageUrl": "https://radio.example/"
                }
            ])
        );

        let updated = stack
            .rest(
                "updateInternetRadioStation.view",
                &alice,
                &[
                    ("id", &alpha),
                    ("name", "Alpha Two"),
                    ("streamUrl", "https://alpha.example/two"),
                    ("homepageUrl", "https://alpha.example/"),
                ],
            )
            .await;
        assert_eq!(updated.status, 200);
        let xml = stack
            .rest("getInternetRadioStations", &bob, &[("f", "xml")])
            .await;
        let xml = String::from_utf8(xml.body.as_bytes().unwrap().to_vec()).unwrap();
        assert!(
            xml.contains(&format!(
                "<internetRadioStation id=\"{alpha}\" name=\"Alpha Two\" streamUrl=\"https://alpha.example/two\" homePageUrl=\"https://alpha.example/\"/>"
            )),
            "{xml}"
        );

        let denied = stack
            .rest("deleteInternetRadioStation", &bob, &[("id", &alpha)])
            .await;
        let denied = rest_json(&denied);
        assert_eq!(denied["subsonic-response"]["error"]["code"], 50);
        let deleted = stack
            .rest("deleteInternetRadioStation", &alice, &[("id", &alpha)])
            .await;
        let deleted = rest_json(&deleted);
        assert_eq!(deleted["subsonic-response"]["status"], "ok");

        let (status, _) = stack.json(Method::Delete, &path, &alice, None).await;
        assert_eq!(status, 204);
        let (status, body) = stack.json(Method::Get, &path, &bob, None).await;
        assert_eq!((status, error_code(&body)), (404, "radio.not_found"));
        let (status, page) = stack
            .json(Method::Get, "/api/v1/radio/stations", &bob, None)
            .await;
        assert_eq!(status, 200);
        assert_eq!(page["items"], json!([]));

        let (_, capabilities) = stack
            .json(Method::Get, "/api/v1/capabilities", "", None)
            .await;
        assert!(
            capabilities["modules"]
                .as_array()
                .unwrap()
                .contains(&json!("radio"))
        );
    })
    .unwrap();
}

#[test]
fn a_broken_upstream_reconnects_for_its_listeners() {
    TokioRuntime::block_on(async {
        let server = FakeStation::start();
        let stack = Stack::new("reconnect", server.port, LIMITS).await;
        let flaky = create(&stack, "Flaky", &server.url("/flaky")).await;
        let Body::Stream(mut body) = listen(&stack, &flaky).await else {
            panic!("a live stream body");
        };
        let heard = stack
            .within(Duration::from_secs(20), read_at_least(&mut body, 12_288))
            .await
            .unwrap();
        let cut = usize::try_from(FLAKY_BYTES).unwrap();
        assert_eq!(heard[..cut], expected(0, cut));
        assert_eq!(heard[cut..], expected(0, heard.len() - cut));
        assert_eq!(server.counters.live_accepted.load(Ordering::SeqCst), 2);
    })
    .unwrap();
}
