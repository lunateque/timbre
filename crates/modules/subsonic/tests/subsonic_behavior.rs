//! Behavioral tests for `subsonic`: auth denials, `getNowPlaying` privacy
//! toggle, `getUser`/`getUsers` authorization, `transcodeParams` verification,
//! format/extension contracts, and where `stream` takes its bitrate and format.

mod support;

use support::{Served, build_kernel, dispatch, dispatch_raw, served};
use timbre_kernel::http::Method;
use timbre_kernel::media::TargetCodec::{Aac, Mp3, Opus};

#[test]
fn now_playing_is_private_by_default_and_shared_when_configured() {
    let private_k = build_kernel("", false);
    let (_, body) = dispatch(
        &private_k,
        Method::Get,
        "/rest/getNowPlaying",
        &[("apiKey", "alice_key"), ("f", "json")],
        Vec::new(),
    );
    let entries = body["subsonic-response"]["nowPlaying"]["entry"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["username"], "alice");

    let shared_k = build_kernel("[subsonic]\nshare_now_playing = true\n", false);
    let (_, body) = dispatch(
        &shared_k,
        Method::Get,
        "/rest/getNowPlaying",
        &[("apiKey", "alice_key"), ("f", "json")],
        Vec::new(),
    );
    let entries = body["subsonic-response"]["nowPlaying"]["entry"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 2);
}

#[test]
fn auth_denials_and_format_rules_match_opensubsonic() {
    let k = build_kernel("", false);

    let (st, ext) = dispatch(
        &k,
        Method::Get,
        "/rest/getOpenSubsonicExtensions",
        &[],
        Vec::new(),
    );
    assert_eq!(st, 200);
    assert_eq!(ext["subsonic-response"]["status"], "ok");
    let names: Vec<&str> = ext["subsonic-response"]["openSubsonicExtensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"apiKeyAuthentication"));
    assert!(names.contains(&"transcoding"));

    let (_, d10) = dispatch(&k, Method::Get, "/rest/ping", &[("f", "json")], Vec::new());
    assert_eq!(d10["subsonic-response"]["error"]["code"], 10);
    let (_, d44) = dispatch(
        &k,
        Method::Get,
        "/rest/ping",
        &[("apiKey", "wrong"), ("f", "json")],
        Vec::new(),
    );
    assert_eq!(d44["subsonic-response"]["error"]["code"], 44);
    let (_, d43) = dispatch(
        &k,
        Method::Get,
        "/rest/ping",
        &[("apiKey", "alice_key"), ("u", "alice")],
        Vec::new(),
    );
    assert_eq!(d43["subsonic-response"]["error"]["code"], 43);
    let (_, d41) = dispatch(
        &k,
        Method::Get,
        "/rest/ping",
        &[("u", "alice"), ("t", "00"), ("s", "salt")],
        Vec::new(),
    );
    assert_eq!(d41["subsonic-response"]["error"]["code"], 41);
    let (_, d42) = dispatch(
        &k,
        Method::Get,
        "/rest/ping",
        &[("u", "alice"), ("p", "pw")],
        Vec::new(),
    );
    assert_eq!(d42["subsonic-response"]["error"]["code"], 42);
    let (_, d50) = dispatch(
        &k,
        Method::Get,
        "/rest/ping",
        &[("apiKey", "nolisten_key")],
        Vec::new(),
    );
    assert_eq!(d50["subsonic-response"]["error"]["code"], 50);

    let jsonp_raw = dispatch_raw(
        &k,
        Method::Get,
        "/rest/ping",
        &[
            ("apiKey", "alice_key"),
            ("f", "jsonp"),
            ("callback", "evil_cb"),
        ],
        Vec::new(),
    );
    assert_eq!(
        jsonp_raw.header("content-type"),
        Some(b"application/json; charset=utf-8".as_slice())
    );
    assert_eq!(
        jsonp_raw.header("x-content-type-options"),
        Some(b"nosniff".as_slice())
    );
    let jsonp_text = String::from_utf8(jsonp_raw.body.as_bytes().unwrap().to_vec()).unwrap();
    assert!(!jsonp_text.contains("evil_cb"));
    let jsonp: timbre_edge_subsonic::serde_json::Value =
        timbre_edge_subsonic::serde_json::from_str(&jsonp_text).unwrap();
    assert_eq!(jsonp["subsonic-response"]["status"], "failed");

    // Explicit `f=xml` on a failed auth preserves error code 44 instead of 0.
    let (_, xml_auth_err) = dispatch(
        &k,
        Method::Get,
        "/rest/ping",
        &[("apiKey", "wrong"), ("f", "xml")],
        Vec::new(),
    );
    assert_eq!(xml_auth_err["subsonic-response"]["error"]["code"], 44);

    let (_, xml) = dispatch(
        &k,
        Method::Get,
        "/rest/ping",
        &[("apiKey", "alice_key"), ("f", "xml")],
        Vec::new(),
    );
    assert_eq!(xml["subsonic-response"]["status"], "failed");
}

#[test]
fn user_authorization_throttling_and_unsupported_routes_match_opensubsonic() {
    let k = build_kernel("", false);

    let (_, other_user) = dispatch(
        &k,
        Method::Get,
        "/rest/getUser",
        &[("apiKey", "alice_key"), ("username", "admin")],
        Vec::new(),
    );
    assert_eq!(other_user["subsonic-response"]["error"]["code"], 50);
    let (_, all_users) = dispatch(
        &k,
        Method::Get,
        "/rest/getUsers",
        &[("apiKey", "alice_key")],
        Vec::new(),
    );
    assert_eq!(all_users["subsonic-response"]["error"]["code"], 50);
    let (_, admin_users) = dispatch(
        &k,
        Method::Get,
        "/rest/getUsers",
        &[("apiKey", "admin_key")],
        Vec::new(),
    );
    assert_eq!(
        admin_users["subsonic-response"]["users"]["user"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let (_, unsup) = dispatch(
        &k,
        Method::Get,
        "/rest/getPodcasts",
        &[("apiKey", "alice_key")],
        Vec::new(),
    );
    assert_eq!(unsup["subsonic-response"]["error"]["code"], 0);
    assert_eq!(
        unsup["subsonic-response"]["error"]["message"],
        "not supported"
    );

    let tk = build_kernel("", true);
    let (st429, body429) = dispatch(
        &tk,
        Method::Get,
        "/rest/ping",
        &[("apiKey", "alice_key")],
        Vec::new(),
    );
    assert_eq!(st429, 429);
    assert_eq!(body429["subsonic-response"]["status"], "failed");
}

#[test]
fn transcode_decision_token_is_bound_to_user_and_track() {
    let k = build_kernel("", false);
    let client_info = br#"{"name":"App","transcodingProfiles":[{"container":"ogg","audioCodec":"opus","protocol":"http"}]}"#;
    let (_, dec) = dispatch(
        &k,
        Method::Post,
        "/rest/getTranscodeDecision",
        &[
            ("apiKey", "alice_key"),
            ("mediaId", "tr-t1"),
            ("mediaType", "song"),
        ],
        client_info.to_vec(),
    );
    let td = &dec["subsonic-response"]["transcodeDecision"];
    assert_eq!(td["canDirectPlay"], false);
    assert_eq!(td["canTranscode"], true);
    let token = td["transcodeParams"].as_str().unwrap();

    let resp = dispatch_raw(
        &k,
        Method::Head,
        "/rest/getTranscodeStream",
        &[
            ("apiKey", "alice_key"),
            ("mediaId", "tr-t1"),
            ("transcodeParams", token),
        ],
        Vec::new(),
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("content-type"), Some(b"audio/ogg".as_slice()));

    let (_, replay_user) = dispatch(
        &k,
        Method::Get,
        "/rest/getTranscodeStream",
        &[
            ("apiKey", "admin_key"),
            ("mediaId", "tr-t1"),
            ("transcodeParams", token),
        ],
        Vec::new(),
    );
    assert_eq!(replay_user["subsonic-response"]["error"]["code"], 10);

    let (_, replay_track) = dispatch(
        &k,
        Method::Get,
        "/rest/getTranscodeStream",
        &[
            ("apiKey", "alice_key"),
            ("mediaId", "tr-t2"),
            ("transcodeParams", token),
        ],
        Vec::new(),
    );
    assert_eq!(replay_track["subsonic-response"]["error"]["code"], 10);
}

#[test]
fn hostile_inputs_are_bounded_without_panicking() {
    let k = build_kernel("", false);

    // Overflowing `time=u64::MAX` in scrobble returns error 10 without panicking.
    let (_, bad_time) = dispatch(
        &k,
        Method::Get,
        "/rest/scrobble",
        &[
            ("apiKey", "alice_key"),
            ("id", "tr-t1"),
            ("time", "18446744073709551615"),
        ],
        Vec::new(),
    );
    assert_eq!(bad_time["subsonic-response"]["error"]["code"], 10);

    // Overlong search query (>256 B) is rejected with error 10.
    let long_q = "a".repeat(300);
    let (_, bad_q) = dispatch(
        &k,
        Method::Get,
        "/rest/search3",
        &[("apiKey", "alice_key"), ("query", &long_q)],
        Vec::new(),
    );
    assert_eq!(bad_q["subsonic-response"]["error"]["code"], 10);

    // ClientInfo Cartesian-product amplification bomb is rejected with error 10.
    let many: Vec<&str> = vec!["a"; 40];
    let bomb = timbre_edge_subsonic::serde_json::json!({
        "directPlayProfiles": [{ "containers": many, "audioCodecs": many }]
    })
    .to_string();
    let (_, bad_ci) = dispatch(
        &k,
        Method::Post,
        "/rest/getTranscodeDecision",
        &[
            ("apiKey", "alice_key"),
            ("mediaId", "tr-t1"),
            ("mediaType", "song"),
        ],
        bomb.into_bytes(),
    );
    assert_eq!(bad_ci["subsonic-response"]["error"]["code"], 10);
}

type Query<'a> = &'a [(&'a str, &'a str)];

// The fake source is a 900 kbps FLAC. `phone_key` carries 192 kbps AAC,
// `car_key` raw and `tablet_key` a 1000 kbps cap; `alice_key` has no device.
#[test]
fn stream_takes_each_parameter_from_client_then_device_then_server() {
    let none = build_kernel("", false);
    assert_eq!(served(&none, "alice_key", &[]), Served::Original);
    assert_eq!(
        served(&none, "phone_key", &[]),
        Served::Transcode(Aac, Some(192))
    );

    let server = build_kernel(
        "[subsonic]\ndefault_max_bitrate=320\ndefault_format='mp3'",
        false,
    );
    let cases: [(&str, Query, Served); 10] = [
        ("alice_key", &[], Served::Transcode(Mp3, Some(320))),
        ("phone_key", &[], Served::Transcode(Aac, Some(192))),
        (
            "phone_key",
            &[("maxBitRate", "96")],
            Served::Transcode(Aac, Some(96)),
        ),
        (
            "phone_key",
            &[("maxBitRate", "0")],
            Served::Transcode(Aac, Some(192)),
        ),
        (
            "phone_key",
            &[("format", "opus")],
            Served::Transcode(Opus, Some(192)),
        ),
        ("phone_key", &[("format", "raw")], Served::Original),
        ("car_key", &[], Served::Original),
        (
            "car_key",
            &[("maxBitRate", "96")],
            Served::Transcode(Opus, Some(96)),
        ),
        (
            "car_key",
            &[("format", "opus")],
            Served::Transcode(Opus, None),
        ),
        ("tablet_key", &[], Served::Transcode(Mp3, Some(1000))),
    ];
    for (key, query, expected) in cases {
        assert_eq!(served(&server, key, query), expected, "{key} {query:?}");
    }

    // A cap alone transcodes only a source above it, so the tablet's cap
    // over the source plays the file while the server's lower cap would not.
    let cap_only = build_kernel("[subsonic]\ndefault_max_bitrate = 320\n", false);
    assert_eq!(
        served(&cap_only, "alice_key", &[]),
        Served::Transcode(Opus, Some(320))
    );
    assert_eq!(served(&cap_only, "tablet_key", &[]), Served::Original);
}

#[test]
fn out_of_range_stream_and_cover_settings_fail_the_config_check() {
    for setting in [
        "default_max_bitrate = 5",
        "default_format = 'flac'",
        "max_cover_art_size = 0",
        "max_cover_art_size = 8193",
    ] {
        let toml = format!("[subsonic]\n{setting}\n");
        assert_eq!(
            support::config_failure(&toml),
            "subsonic.invalid_config",
            "{setting}"
        );
    }
}
