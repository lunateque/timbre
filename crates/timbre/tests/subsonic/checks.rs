//! Legacy and media/stream full-stack assertions shared by `tests/subsonic`.

#![expect(
    clippy::unwrap_used,
    reason = "integration assertions must fail the test loudly"
)]

use crate::harness::{FullStack, drain_body, hex_encode};
use timbre_kernel::http::Method;

pub(crate) fn check_legacy(stack: &FullStack, key: &str, has_legacy: bool, has_catalog: bool) {
    if has_legacy {
        let xml_resp = stack.send_raw(Method::Get, "/rest/ping", &[("apiKey", key)], &[], vec![]);
        assert_eq!(
            xml_resp.header("content-type"),
            Some(b"application/xml; charset=utf-8".as_slice())
        );
        let xml_text = String::from_utf8(xml_resp.body.as_bytes().unwrap().to_vec()).unwrap();
        assert!(xml_text.contains("<subsonic-response"));
        assert!(xml_text.contains("status=\"ok\""));

        let enc_pw = format!("enc:{}", hex_encode(key.as_bytes()));
        assert_eq!(
            stack
                .json("/rest/ping", &[("u", "alice"), ("p", &enc_pw)])
                .pointer("/subsonic-response/status")
                .unwrap(),
            "ok"
        );
        let salt = "salty42";
        let md5_hex =
            hex_encode(timbre_edge_crypto::md5_pair(key.as_bytes(), salt.as_bytes()).as_bytes());
        assert_eq!(
            stack
                .json(
                    "/rest/ping",
                    &[("u", "alice"), ("t", &md5_hex), ("s", salt)]
                )
                .pointer("/subsonic-response/status")
                .unwrap(),
            "ok"
        );
        check_legacy_endpoints(stack, has_catalog);
    } else {
        let resp = stack.send_raw(Method::Get, "/rest/ping", &[("apiKey", key)], &[], vec![]);
        assert_eq!(
            resp.header("content-type"),
            Some(b"application/json; charset=utf-8".as_slice())
        );
        let xml_err = stack.send_raw(
            Method::Get,
            "/rest/ping",
            &[("apiKey", key), ("f", "xml")],
            &[],
            vec![],
        );
        let xml_json: timbre_edge_subsonic::serde_json::Value =
            timbre_edge_subsonic::serde_json::from_slice(xml_err.body.as_bytes().unwrap()).unwrap();
        assert_eq!(
            xml_json.pointer("/subsonic-response/error/code").unwrap(),
            0
        );
        assert_eq!(
            stack
                .json("/rest/ping", &[("u", "alice"), ("t", "00"), ("s", "salt")])
                .pointer("/subsonic-response/error/code")
                .unwrap(),
            41
        );
        assert_eq!(
            stack
                .json("/rest/ping", &[("u", "alice"), ("p", key)])
                .pointer("/subsonic-response/error/code")
                .unwrap(),
            42
        );
        assert_eq!(
            stack
                .authed_json("/rest/search2", &[("query", "")])
                .pointer("/subsonic-response/error/message")
                .unwrap(),
            "not supported"
        );
    }
}

fn check_legacy_endpoints(stack: &FullStack, has_catalog: bool) {
    let cases: [(&str, &[(&str, &str)]); 3] = [
        ("/rest/search2", &[("query", "")]),
        ("/rest/getAlbumList", &[("type", "alphabeticalByName")]),
        ("/rest/getStarred", &[]),
    ];
    for (path, params) in cases {
        let res = stack.authed_json(path, params);
        if has_catalog {
            assert_eq!(res.pointer("/subsonic-response/status").unwrap(), "ok");
        } else {
            assert_eq!(res.pointer("/subsonic-response/error/code").unwrap(), 0);
            assert_eq!(
                res.pointer("/subsonic-response/error/message").unwrap(),
                "not available on this server"
            );
        }
    }
}

pub(crate) fn check_media(stack: &FullStack, key: &str, track_id: &str, has_media: bool) {
    if has_media {
        let partial = stack.send_raw(
            Method::Get,
            "/rest/stream",
            &[("apiKey", key), ("id", track_id)],
            &[("range", "bytes=0-31")],
            vec![],
        );
        assert_eq!(partial.status, 206);
        assert_eq!(drain_body(partial.body).len(), 32);

        let opus = stack.send_raw(
            Method::Get,
            "/rest/stream",
            &[
                ("apiKey", key),
                ("id", track_id),
                ("format", "opus"),
                ("maxBitRate", "64"),
            ],
            &[],
            vec![],
        );
        assert_eq!(opus.status, 200);
        assert_eq!(opus.header("content-type"), Some(b"audio/ogg".as_slice()));
        assert!(drain_body(opus.body).starts_with(b"OggS"));

        let dl = stack.send_raw(
            Method::Head,
            "/rest/download",
            &[("apiKey", key), ("id", track_id)],
            &[],
            vec![],
        );
        assert_eq!(dl.status, 200);
        assert!(dl.header("content-disposition").is_some());
    } else {
        assert_eq!(
            stack
                .authed_json("/rest/stream", &[("id", track_id)])
                .pointer("/subsonic-response/error/message")
                .unwrap(),
            "not available on this server"
        );
    }
}
