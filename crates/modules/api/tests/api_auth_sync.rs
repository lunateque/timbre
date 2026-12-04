//! Behavioral tests for `/api/v1/capabilities`, auth flows, device logout,
//! delta sync, and missing-port resilience.

mod support;

use support::{Features, Harness};
use timbre_edge_api::serde_json;
use timbre_kernel::http::Method;

#[test]
fn capabilities_reports_registered_auth_modes_and_modules_dynamically() {
    let full = Harness::new(Features::default(), "");
    let resp = full.send(Method::Get, "/api/v1/capabilities", &[], &[], &[], false);
    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("cache-control"), Some(b"no-cache".as_slice()));
    let body: serde_json::Value = serde_json::from_slice(resp.body.as_bytes().unwrap()).unwrap();
    assert_eq!(body["protocol"], "v1");
    assert_eq!(
        body["auth_modes"],
        serde_json::json!(["api_key", "bearer", "forwarded"])
    );
    assert_eq!(
        body["modules"],
        serde_json::json!([
            "catalog",
            "stream",
            "artwork",
            "folders",
            "playlists",
            "activity",
            "directory",
            "device_control"
        ])
    );
    assert_eq!(
        body["transcode_codecs"],
        serde_json::json!(["opus", "aac", "mp3"])
    );
    assert_eq!(body["max_page_limit"], 500);

    // Partial server: only api_key + catalog registered.
    let partial = Harness::new(
        Features {
            api_key: true,
            bearer: false,
            forwarded: false,
            catalog: true,
            media: false,
            artwork: false,
            folders: false,
            playlists: false,
            activity: false,
            directory: false,
            device_control: false,
        },
        "",
    );
    let (status, cap) = partial.json(Method::Get, "/api/v1/capabilities", &[], &[], &[]);
    assert_eq!(status, 200);
    assert_eq!(cap["auth_modes"], serde_json::json!(["api_key"]));
    assert_eq!(cap["modules"], serde_json::json!(["catalog"]));
    assert_eq!(cap["transcode_codecs"], serde_json::json!([]));
}

#[test]
fn auth_modes_denials_device_ownership_and_logout_revocation() {
    let h = Harness::new(Features::default(), "");

    // Missing credentials -> 401 api.unauthorized + WWW-Authenticate.
    let missing = h.send(Method::Get, "/api/v1/auth/me", &[], &[], &[], false);
    assert_eq!(missing.status, 401);
    assert_eq!(
        missing.header("www-authenticate"),
        Some(b"ApiKey, Bearer".as_slice())
    );
    let err: serde_json::Value = serde_json::from_slice(missing.body.as_bytes().unwrap()).unwrap();
    assert_eq!(err["error"]["code"], "api.unauthorized");

    // Untrusted Remote-User is ignored -> 401 api.unauthorized.
    let untrusted = h.send(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("remote-user", "alice")],
        &[],
        false,
    );
    assert_eq!(untrusted.status, 401);

    // Bearer token succeeds and logout returns revoked=false.
    let (st, bearer_me) = h.json(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("authorization", "Bearer oidc_alice")],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(bearer_me["user"], "alice");
    assert!(bearer_me["device"].is_null());
    let (st, bearer_out) = h.json(
        Method::Post,
        "/api/v1/auth/logout",
        &[],
        &[("authorization", "Bearer oidc_alice")],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(bearer_out["revoked"], false);

    // Conflicting headers -> 401 api.auth_conflict.
    let (st, conflict) = h.json(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[
            ("x-timbre-key", "alice_key"),
            ("authorization", "Bearer oidc_alice"),
        ],
        &[],
    );
    assert_eq!(st, 401);
    assert_eq!(conflict["error"]["code"], "api.auth_conflict");

    // Missing `api.listen` permission -> 403 api.forbidden.
    let (st, forb) = h.json(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("x-timbre-key", "nolisten_key")],
        &[],
    );
    assert_eq!(st, 403);
    assert_eq!(forb["error"]["code"], "api.forbidden");

    // Foreign-owned device id on principal is never returned or advertised revocable.
    let (st, mismatch) = h.json(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("x-timbre-key", "mismatched_dev_key")],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(mismatch["user"], "alice");
    assert!(mismatch["device"].is_null());
    assert_eq!(mismatch["can_revoke_device"], false);
}

#[test]
fn trusted_proxy_forward_auth_and_csrf_content_type_rules() {
    let h = Harness::new(Features::default(), "");

    let fwd = h.send(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("remote-user", "alice")],
        &[],
        true,
    );
    assert_eq!(fwd.status, 200);
    let fwd_me: serde_json::Value = serde_json::from_slice(fwd.body.as_bytes().unwrap()).unwrap();
    assert_eq!(fwd_me["user"], "alice");
    assert!(fwd_me["device"].is_null());
    assert_eq!(fwd_me["can_revoke_device"], false);

    // Trusted-proxy mutations without `Content-Type: application/json` return 415.
    for path in ["/api/v1/auth/logout", "/api/v1/library/scan"] {
        let blocked = h.send(
            Method::Post,
            path,
            &[],
            &[("x-forwarded-user", "alice")],
            &[],
            true,
        );
        assert_eq!(blocked.status, 415, "CSRF guard for {path}");
    }

    let fwd_logout = h.send(
        Method::Post,
        "/api/v1/auth/logout",
        &[],
        &[
            ("x-forwarded-user", "alice"),
            ("content-type", "application/json"),
        ],
        &[],
        true,
    );
    assert_eq!(fwd_logout.status, 200);
    let fwd_out: serde_json::Value =
        serde_json::from_slice(fwd_logout.body.as_bytes().unwrap()).unwrap();
    assert_eq!(fwd_out["revoked"], false);
    assert!(fwd_out["device_id"].is_null());
}

#[test]
fn api_key_auth_returns_device_and_logout_revokes_only_calling_device() {
    let h = Harness::new(Features::default(), "");

    // ApiKey auth returns device metadata and logout revokes ONLY the calling device.
    let (st, me) = h.json(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("authorization", "ApiKey alice_key")],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(me["user"], "alice");
    assert_eq!(me["device"]["id"], "dev_alice");
    assert_eq!(me["device"]["label"], "Desktop");
    assert_eq!(me["can_revoke_device"], true);

    let (st, out) = h.json(
        Method::Post,
        "/api/v1/auth/logout",
        &[],
        &[("x-timbre-key", "alice_key")],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(out["revoked"], true);
    assert_eq!(out["device_id"], "dev_alice");

    // Revoked device key fails immediately while Bob's device still works.
    let (st, after) = h.json(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("x-timbre-key", "alice_key")],
        &[],
    );
    assert_eq!(st, 401);
    assert_eq!(after["error"]["code"], "api.unauthorized");

    let (st, bob) = h.json(
        Method::Get,
        "/api/v1/auth/me",
        &[],
        &[("x-timbre-key", "bob_key")],
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(bob["user"], "bob");
}

#[test]
fn delta_sync_bootstrap_pagination_tombstones_reset_and_validation() {
    let h = Harness::new(Features::default(), "");
    let auth = [("x-timbre-key", "alice_key")];

    // Full bootstrap (no *_since params) returns live rows across all three domains.
    let (st, full) = h.json(Method::Get, "/api/v1/sync", &[], &auth, &[]);
    assert_eq!(st, 200);
    assert_eq!(full["catalog"]["latest_seq"], 5);
    assert_eq!(full["catalog"]["next_cursor"], "5");
    assert_eq!(full["catalog"]["artists"].as_array().unwrap().len(), 1);
    assert_eq!(full["catalog"]["tracks"][0]["container"], "flac");
    assert_eq!(full["catalog"]["tracks"][0]["codec"], "flac");
    assert_eq!(full["catalog"]["tracks"][0]["validator"], "deadbeef01");
    assert_eq!(full["catalog"]["tombstones"], serde_json::json!([]));
    assert_eq!(full["playlists"]["next_cursor"], "2");
    assert_eq!(full["playlists"]["tombstones"], serde_json::json!([]));
    assert_eq!(full["activity"]["next_cursor"], "3");
    assert_eq!(full["activity"]["stars"][0]["kind"], "track");
    assert_eq!(full["activity"]["tombstones"], serde_json::json!([]));

    // Incremental delta sync returns tombstones across all three domains.
    let (st, delta) = h.json(
        Method::Get,
        "/api/v1/sync",
        &[
            ("catalog_since", "4"),
            ("playlists_since", "1"),
            ("activity_since", "2"),
        ],
        &auth,
        &[],
    );
    assert_eq!(st, 200);
    assert_eq!(delta["catalog"]["tombstones"][0]["id"], "tr_deleted");
    assert_eq!(delta["playlists"]["tombstones"][0]["id"], "pl_old");
    assert_eq!(delta["activity"]["tombstones"][0]["kind"], "star");
    assert_eq!(delta["activity"]["tombstones"][0]["entity_kind"], "album");

    // Multi-page bootstrap succeeds even when pruned floor (4) > page 1 seqs (1, 2, 3).
    *h.catalog.sync_reset_below.lock().unwrap() = 4;
    let mut cursor = "0".to_owned();
    let mut got_artist = false;
    let mut got_album = false;
    let mut got_track = false;
    for _ in 0..10 {
        let (st, page) = h.json(
            Method::Get,
            "/api/v1/sync",
            &[("catalog_since", &cursor), ("limit", "1")],
            &auth,
            &[],
        );
        assert_eq!(st, 200);
        assert!(page.get("playlists").is_none());
        assert!(page.get("activity").is_none());
        assert_eq!(page["catalog"]["reset_required"], false);
        got_artist |= !page["catalog"]["artists"].as_array().unwrap().is_empty();
        got_album |= !page["catalog"]["albums"].as_array().unwrap().is_empty();
        got_track |= !page["catalog"]["tracks"].as_array().unwrap().is_empty();
        cursor = page["catalog"]["next_cursor"].as_str().unwrap().to_owned();
        if page["catalog"]["has_more"] == false {
            break;
        }
    }
    assert!(got_artist && got_album && got_track);
    assert_eq!(cursor, "5");

    // Delta cursor or stale bootstrap anchor behind pruned floor triggers reset_required.
    for stale in ["2", "b:1:3"] {
        let (st, reset) = h.json(
            Method::Get,
            "/api/v1/sync",
            &[("catalog_since", stale)],
            &auth,
            &[],
        );
        assert_eq!(st, 200);
        assert_eq!(reset["catalog"]["reset_required"], true);
        assert_eq!(reset["catalog"]["next_cursor"], "0");
    }

    // limit=0 and malformed sync cursors rejected with 400 api.invalid_param.
    for query in [
        &[("catalog_since", "0"), ("limit", "0")][..],
        &[("catalog_since", "")][..],
        &[("catalog_since", "b:0:0")][..],
        &[("catalog_since", "b:5:3")][..],
        &[("catalog_since", "-1")][..],
    ] {
        let (st, bad) = h.json(Method::Get, "/api/v1/sync", query, &auth, &[]);
        assert_eq!(st, 400, "expected 400 for {query:?}");
        assert_eq!(bad["error"]["code"], "api.invalid_param");
    }
}

#[test]
fn missing_optional_ports_return_501_unavailable_json() {
    let h = Harness::new(
        Features {
            api_key: true,
            bearer: false,
            forwarded: false,
            catalog: false,
            media: false,
            artwork: false,
            folders: false,
            playlists: false,
            activity: false,
            directory: true,
            device_control: false,
        },
        "",
    );
    let auth = [("x-timbre-key", "alice_key")];
    for (method, path, query) in [
        (Method::Get, "/api/v1/albums", &[][..]),
        (Method::Get, "/api/v1/folders", &[][..]),
        (Method::Get, "/api/v1/playlists", &[][..]),
        (Method::Get, "/api/v1/play-queue", &[][..]),
        (
            Method::Get,
            "/api/v1/artwork/al-1-0123456789abcdef0123456789abcdef",
            &[][..],
        ),
        (Method::Get, "/api/v1/stream/tr1", &[][..]),
        (Method::Post, "/api/v1/auth/logout", &[][..]),
        (Method::Get, "/api/v1/sync", &[("playlists_since", "0")][..]),
    ] {
        let (st, err) = h.json(method, path, query, &auth, &[]);
        assert_eq!(st, 501, "expected 501 for {method:?} {path}");
        assert_eq!(err["error"]["code"], "api.unavailable");
    }

    // Bootstrap sync with no domain ports returns empty JSON object (200).
    let (st, empty) = h.json(Method::Get, "/api/v1/sync", &[], &auth, &[]);
    assert_eq!(st, 200);
    assert_eq!(empty, serde_json::json!({}));
}
