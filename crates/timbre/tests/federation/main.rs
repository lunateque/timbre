//! Cross-crate end-to-end test exercising Slice 3.0c across `providers`,
//! `entities`, `stream`, `activity`, `playlists`, `library`, `auth`, and `api`
//! against the real compiled `provider-fixture` binary.

#![expect(
    clippy::unwrap_used,
    reason = "integration assertions must fail loudly"
)]

mod harness;
mod stream_checks;

use harness::FedStack;
use std::sync::atomic::Ordering;
use timbre_edge_api::serde_json::{self, Value, json};
use timbre_edge_runtime::TokioRuntime;
use timbre_kernel::http::Method;

#[test]
fn end_to_end_federated_providers_entities_streaming_and_legacy_isolation() {
    TokioRuntime::block_on(async {
        let stack = FedStack::with("slice-3-0c", "", &[]).await;
        let alice = stack.alice_key.as_str();
        let bob = stack.bob_key.as_str();
        let local_id = stack.local_track_id.as_str();

        link_alice(&stack, alice).await;
        verify_remote_artwork(&stack, alice, bob).await;
        let (pl_id, entities_cursor) =
            verify_federated_materialization_and_sync(&stack, alice, local_id).await;
        verify_legacy_and_non_owner_isolation(&stack, alice, bob, local_id, &pl_id).await;
        stream_checks::verify_play_queue_scoping(&stack, alice, local_id).await;
        stream_checks::verify_streaming_and_unlink(&stack, alice, &entities_cursor).await;
    })
    .unwrap();
}

async fn link_alice(stack: &FedStack, alice: &str) {
    let alice_local = [("x-timbre-key", alice)];
    let alice_local_json = [
        ("x-timbre-key", alice),
        ("content-type", "application/json"),
    ];

    let (st, list_before) = stack
        .json(Method::Get, "/api/v1/providers", &[], &alice_local, &[])
        .await;
    assert_eq!(st, 200);
    assert_eq!(list_before.pointer("/providers/0/id").unwrap(), "fixture");
    assert_eq!(
        list_before.pointer("/providers/0/account_linked").unwrap(),
        false
    );

    let (st, _) = stack
        .json(
            Method::Post,
            "/api/v1/providers/fixture/link",
            &[],
            &alice_local_json,
            b"{}",
        )
        .await;
    assert_eq!(st, 200);
    let (st, linked) = stack
        .json(
            Method::Post,
            "/api/v1/providers/fixture/link/complete",
            &[],
            &alice_local_json,
            br#"{"method":"oauth_pkce","secret":"tok-alice-e2e"}"#,
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(linked.pointer("/account_linked").unwrap(), true);
}

async fn verify_remote_artwork(stack: &FedStack, alice: &str, bob: &str) {
    let alice_local = [("x-timbre-key", alice)];
    let bob_local = [("x-timbre-key", bob)];

    let (st, search) = stack
        .json(
            Method::Get,
            "/api/v1/providers/fixture/search",
            &[("q", "demo")],
            &alice_local,
            &[],
        )
        .await;
    assert_eq!(st, 200);
    let art_id = search
        .pointer("/items/0/art_id")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        art_id.starts_with("pa~"),
        "expected pa~ art id, got {art_id}"
    );

    let bob_miss = stack
        .send(
            Method::Get,
            &format!("/api/v1/artwork/{art_id}"),
            &[],
            &bob_local,
            &[],
        )
        .await;
    assert_eq!(bob_miss.status, 404);
    assert_eq!(stack.art_hits.load(Ordering::SeqCst), 0);

    let alice_art = stack
        .send(
            Method::Get,
            &format!("/api/v1/artwork/{art_id}"),
            &[],
            &alice_local,
            &[],
        )
        .await;
    assert_eq!(alice_art.status, 200);
    assert_eq!(
        alice_art.header("content-type"),
        Some(b"image/jpeg".as_slice())
    );
    assert!(
        alice_art
            .body
            .as_bytes()
            .unwrap()
            .starts_with(&[0xFF, 0xD8])
    );
    assert_eq!(stack.art_hits.load(Ordering::SeqCst), 1);

    let thumb = stack
        .send(
            Method::Get,
            &format!("/api/v1/artwork/{art_id}"),
            &[("size", "32")],
            &alice_local,
            &[],
        )
        .await;
    assert_eq!(thumb.status, 200);
    assert_eq!(stack.art_hits.load(Ordering::SeqCst), 1);

    let bob_hit = stack
        .send(
            Method::Get,
            &format!("/api/v1/artwork/{art_id}"),
            &[("size", "32")],
            &bob_local,
            &[],
        )
        .await;
    assert_eq!(bob_hit.status, 200);
    assert_eq!(bob_hit.body.as_bytes(), thumb.body.as_bytes());
    assert_eq!(stack.art_hits.load(Ordering::SeqCst), 1);
}

async fn verify_federated_materialization_and_sync(
    stack: &FedStack,
    alice: &str,
    local_id: &str,
) -> (String, String) {
    let alice_fed = [
        ("x-timbre-key", alice),
        ("x-timbre-capabilities", "entities=1"),
    ];
    let alice_fed_json = [
        ("x-timbre-key", alice),
        ("x-timbre-capabilities", "entities=1"),
        ("content-type", "application/json"),
    ];

    assert_eq!(
        stack
            .send(
                Method::Put,
                "/api/v1/favorites/track/fixture~t1",
                &[],
                &alice_fed,
                &[],
            )
            .await
            .status,
        204
    );

    let create_body = format!(
        r#"{{"name":"Mixed Public","public":true,"track_ids":["{local_id}","fixture~t1","fixture~t2"]}}"#
    );
    let (st, created_pl) = stack
        .json(
            Method::Post,
            "/api/v1/playlists",
            &[],
            &alice_fed_json,
            create_body.as_bytes(),
        )
        .await;
    assert_eq!(st, 201);
    assert_eq!(created_pl.pointer("/song_count").unwrap(), 3);
    let pl_id = created_pl
        .pointer("/id")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();

    let (st, batch) = stack
        .json(
            Method::Get,
            "/api/v1/entities",
            &[("ids", "fixture~t1,fixture~t2"), ("kind", "track")],
            &alice_fed,
            &[],
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(
        batch
            .pointer("/entities")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(batch.pointer("/missing").unwrap(), &json!([]));

    let fed_sync_resp = stack
        .send(Method::Get, "/api/v1/sync", &[], &alice_fed, &[])
        .await;
    assert_eq!(fed_sync_resp.status, 200);
    assert_eq!(
        fed_sync_resp.header("vary"),
        Some(b"X-Timbre-Capabilities".as_slice())
    );
    let fed_sync: Value = serde_json::from_slice(fed_sync_resp.body.as_bytes().unwrap()).unwrap();
    let entities_cursor = fed_sync
        .pointer("/entities/next_cursor")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        fed_sync
            .pointer("/entities/upserts")
            .unwrap()
            .as_array()
            .unwrap()
            .len()
            >= 2
    );
    assert_eq!(
        fed_sync.pointer("/activity/stars/0/id").unwrap(),
        "fixture~t1"
    );
    assert_eq!(
        fed_sync
            .pointer("/playlists/playlists/0/song_count")
            .unwrap(),
        3
    );

    (pl_id, entities_cursor)
}

async fn verify_legacy_and_non_owner_isolation(
    stack: &FedStack,
    alice: &str,
    bob: &str,
    local_id: &str,
    pl_id: &str,
) {
    let alice_local = [("x-timbre-key", alice)];
    let alice_local_json = [
        ("x-timbre-key", alice),
        ("content-type", "application/json"),
    ];
    let bob_fed = [
        ("x-timbre-key", bob),
        ("x-timbre-capabilities", "entities=1"),
    ];

    let local_pl_resp = stack
        .send(
            Method::Get,
            &format!("/api/v1/playlists/{pl_id}"),
            &[],
            &alice_local,
            &[],
        )
        .await;
    assert_eq!(local_pl_resp.status, 200);
    assert_eq!(
        local_pl_resp.header("vary"),
        Some(b"X-Timbre-Capabilities".as_slice())
    );
    let local_pl: Value = serde_json::from_slice(local_pl_resp.body.as_bytes().unwrap()).unwrap();
    assert_eq!(local_pl.pointer("/playlist/song_count").unwrap(), 1);
    assert_eq!(
        local_pl.pointer("/track_ids/items").unwrap(),
        &json!([local_id])
    );

    for patch in [
        format!(r#"{{"replace_track_ids":["{local_id}"]}}"#),
        r#"{"remove_indices":[0]}"#.to_owned(),
    ] {
        let (st, err) = stack
            .json(
                Method::Patch,
                &format!("/api/v1/playlists/{pl_id}"),
                &[],
                &alice_local_json,
                patch.as_bytes(),
            )
            .await;
        assert_eq!(st, 409);
        assert_eq!(err.pointer("/error/code").unwrap(), "playlists.federated");
    }

    let (st, legacy_sync) = stack
        .json(Method::Get, "/api/v1/sync", &[], &alice_local, &[])
        .await;
    assert_eq!(st, 200);
    assert!(legacy_sync.get("entities").is_none());
    assert_eq!(legacy_sync.pointer("/activity/stars").unwrap(), &json!([]));
    assert_eq!(
        legacy_sync
            .pointer("/playlists/playlists/0/song_count")
            .unwrap(),
        1
    );

    let (st, bob_pl) = stack
        .json(
            Method::Get,
            &format!("/api/v1/playlists/{pl_id}"),
            &[],
            &bob_fed,
            &[],
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(bob_pl.pointer("/playlist/song_count").unwrap(), 1);
    assert_eq!(
        bob_pl.pointer("/track_ids/items").unwrap(),
        &json!([local_id])
    );
}
