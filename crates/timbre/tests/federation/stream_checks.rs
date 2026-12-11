//! Remote streaming and unlink tombstone assertions for `tests/federation`.

#![expect(
    clippy::unwrap_used,
    reason = "integration assertions must fail loudly"
)]

use crate::harness::{FedStack, fixture_pattern_byte};
use timbre_edge_api::serde_json::{self, Value, json};
use timbre_kernel::http::Method;

pub(crate) async fn verify_play_queue_scoping(stack: &FedStack, alice: &str, local_id: &str) {
    let alice_local = [("x-timbre-key", alice)];
    let alice_fed_json = [
        ("x-timbre-key", alice),
        ("x-timbre-capabilities", "entities=1"),
        ("content-type", "application/json"),
    ];
    let alice_local_json = [
        ("x-timbre-key", alice),
        ("content-type", "application/json"),
    ];

    let q_body = format!(
        r#"{{"track_ids":["{local_id}","fixture~t1","{local_id}"],"current_index":1,"position_ms":4200}}"#
    );
    assert_eq!(
        stack
            .send(
                Method::Put,
                "/api/v1/play-queue",
                &[],
                &alice_fed_json,
                q_body.as_bytes(),
            )
            .await
            .status,
        204
    );
    let q_local_resp = stack
        .send(Method::Get, "/api/v1/play-queue", &[], &alice_local, &[])
        .await;
    assert_eq!(q_local_resp.status, 200);
    assert_eq!(
        q_local_resp.header("vary"),
        Some(b"X-Timbre-Capabilities".as_slice())
    );
    let q_local: Value = serde_json::from_slice(q_local_resp.body.as_bytes().unwrap()).unwrap();
    assert_eq!(
        q_local.pointer("/queue/track_ids").unwrap(),
        &json!([local_id, local_id])
    );
    assert_eq!(q_local.pointer("/queue/current_index").unwrap(), 1);
    assert_eq!(q_local.pointer("/queue/position_ms").unwrap(), 0);

    let overwrite =
        format!(r#"{{"track_ids":["{local_id}"],"current_index":0,"position_ms":100}}"#);
    assert_eq!(
        stack
            .send(
                Method::Put,
                "/api/v1/play-queue",
                &[],
                &alice_local_json,
                overwrite.as_bytes(),
            )
            .await
            .status,
        204
    );
}

pub(crate) async fn verify_streaming_and_unlink(
    stack: &FedStack,
    alice: &str,
    entities_cursor: &str,
) {
    verify_bytes_and_timed_streaming(stack, alice).await;
    verify_drm_transcode_and_unlink(stack, alice, entities_cursor).await;
}

async fn verify_bytes_and_timed_streaming(stack: &FedStack, alice: &str) {
    let alice_local = [("x-timbre-key", alice)];

    let head_bytes = stack
        .send(
            Method::Head,
            "/api/v1/stream/fixture~t1",
            &[],
            &alice_local,
            &[],
        )
        .await;
    assert_eq!(head_bytes.status, 200);
    assert_eq!(
        head_bytes.header("content-length"),
        Some(b"655360".as_slice())
    );
    assert!(head_bytes.header("etag").is_some());
    assert!(head_bytes.header("last-modified").is_none());
    assert_eq!(FedStack::drain(head_bytes.body).await, b"");

    let range_resp = stack
        .send(
            Method::Get,
            "/api/v1/stream/fixture~t1",
            &[],
            &[
                ("x-timbre-key", alice),
                ("range", "bytes=1000-1099"),
                ("if-modified-since", "Wed, 21 Oct 2099 07:28:00 GMT"),
            ],
            &[],
        )
        .await;
    assert_eq!(range_resp.status, 206);
    assert!(range_resp.header("last-modified").is_none());
    let expected: Vec<u8> = (1000..=1099).map(fixture_pattern_byte).collect();
    assert_eq!(FedStack::drain(range_resp.body).await, expected);

    let ims_full = stack
        .send(
            Method::Get,
            "/api/v1/stream/fixture~t1",
            &[],
            &[
                ("x-timbre-key", alice),
                ("if-modified-since", "Wed, 21 Oct 2099 07:28:00 GMT"),
            ],
            &[],
        )
        .await;
    assert_eq!(ims_full.status, 200);
    assert_eq!(FedStack::drain(ims_full.body).await.len(), 655_360);

    let head_timed = stack
        .send(
            Method::Head,
            "/api/v1/stream/fixture~t2",
            &[],
            &alice_local,
            &[],
        )
        .await;
    assert_eq!(head_timed.status, 200);
    assert_eq!(head_timed.header("accept-ranges"), Some(b"none".as_slice()));
    assert!(head_timed.header("content-length").is_none());
    assert!(head_timed.header("x-timbre-start-ms").is_none());

    let get_timed = stack
        .send(
            Method::Get,
            "/api/v1/stream/fixture~t2",
            &[("offset_ms", "5400")],
            &alice_local,
            &[],
        )
        .await;
    assert_eq!(get_timed.status, 200);
    assert_eq!(get_timed.header("accept-ranges"), Some(b"none".as_slice()));
    assert_eq!(
        get_timed.header("x-timbre-start-ms"),
        Some(b"5000".as_slice())
    );
    assert_ne!(FedStack::drain(get_timed.body).await, [] as [u8; 0]);
}

async fn verify_unseen_and_missing_decisions(stack: &FedStack, alice_local_json: &[(&str, &str)]) {
    // fixture~t3 never appears in search, so only a provider fetch knows it.
    let (st, unseen) = stack
        .json(
            Method::Post,
            "/api/v1/stream/fixture~t3/decision",
            &[],
            alice_local_json,
            br#"{"direct_play_codecs":["ogg","opus"]}"#,
        )
        .await;
    assert_eq!(st, 200, "{unseen}");
    assert_eq!(unseen.pointer("/source/duration_ms").unwrap(), 200_000);
    assert_eq!(unseen.pointer("/source/sample_rate").unwrap(), 48_000);

    let (st, missing) = stack
        .json(
            Method::Post,
            "/api/v1/stream/fixture~nope/decision",
            &[],
            alice_local_json,
            &[],
        )
        .await;
    assert_eq!(st, 404, "{missing}");
    assert_eq!(missing.pointer("/error/code").unwrap(), "plugin.not_found");
}

async fn verify_drm_transcode_and_unlink(stack: &FedStack, alice: &str, entities_cursor: &str) {
    let alice_local = [("x-timbre-key", alice)];
    let alice_fed = [
        ("x-timbre-key", alice),
        ("x-timbre-capabilities", "entities=1"),
    ];
    let alice_local_json = [
        ("x-timbre-key", alice),
        ("content-type", "application/json"),
    ];

    for method in [Method::Head, Method::Get] {
        let (st, drm) = stack
            .json(
                method,
                "/api/v1/stream/fixture~drm1",
                &[],
                &alice_local,
                &[],
            )
            .await;
        assert_eq!(st, 409);
        assert_eq!(drm.pointer("/error/code").unwrap(), "stream.client_drm");
    }

    let (st, tx_err) = stack
        .json(
            Method::Get,
            "/api/v1/stream/fixture~t1/transcode",
            &[("codec", "opus"), ("bitrate", "96")],
            &alice_local,
            &[],
        )
        .await;
    assert_eq!(st, 501);
    assert_eq!(
        tx_err.pointer("/error/code").unwrap(),
        "stream.remote_transcode_unsupported"
    );

    let (st, dec) = stack
        .json(
            Method::Post,
            "/api/v1/stream/fixture~t1/decision",
            &[],
            &alice_local_json,
            br#"{"direct_play_codecs":["ogg","opus"]}"#,
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(dec.pointer("/mode").unwrap(), "direct");

    verify_unseen_and_missing_decisions(stack, &alice_local_json).await;

    assert_eq!(
        stack
            .send(
                Method::Delete,
                "/api/v1/providers/fixture",
                &[],
                &alice_local,
                &[],
            )
            .await
            .status,
        204
    );
    let (st, delta) = stack
        .json(
            Method::Get,
            "/api/v1/sync",
            &[("entities_since", entities_cursor)],
            &alice_fed,
            &[],
        )
        .await;
    assert_eq!(st, 200);
    let tombstones: Vec<&str> = delta
        .pointer("/entities/tombstones")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.pointer("/id").and_then(|v| v.as_str()))
        .collect();
    assert!(
        tombstones.contains(&"fixture~t1"),
        "missing t1 tombstone: {delta}"
    );
    assert!(
        tombstones.contains(&"fixture~t2"),
        "missing t2 tombstone: {delta}"
    );
}
