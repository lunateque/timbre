//! Item parsing: extended metadata, lenient field types and default scope.

use crate::failures::PluginFailure;
use crate::ops_parse::{WireItem, parse_item};
use serde_json::json;
use timbre_kernel::entity::{ProviderId, SnapshotScope};
use timbre_kernel::providers::ProviderItem;

fn parse(value: serde_json::Value) -> ProviderItem {
    let provider = ProviderId::parse("demo").expect("provider");
    let wire: WireItem = serde_json::from_value(value).expect("wire item");
    parse_item(&provider, wire).expect("item")
}

#[test]
fn mistyped_and_unknown_fields_land_in_ext_without_losing_the_item() {
    let item = parse(json!({
        "native": "t1", "kind": "track", "title": "Song",
        "artists": [{"id": "demo~a1", "name": "Guest", "role": "featured"}],
        "bpm": "fast",
        "genres": ["Rock", 7, "Pop"],
        "play_count": 12.0,
        "formats": [{"codec": "FLAC", "bit_depth": 24, "lossless": true}],
        "preview": {"is_preview": true, "full_duration_ms": 200_000},
        "vendor_score": 9,
        "ext": {"vendor_id": "x"}
    }));
    let meta = &item.snapshot.meta;
    assert_eq!(item.snapshot.title, "Song");
    assert_eq!(item.snapshot.artists[0].role.as_deref(), Some("featured"));
    assert_eq!(meta.bpm, None);
    assert_eq!(meta.genres, ["Rock", "Pop"]);
    assert_eq!(meta.play_count, Some(12));
    assert_eq!(meta.formats[0].codec, "flac");
    assert_eq!(meta.formats[0].bit_depth, Some(24));
    assert_eq!(
        meta.preview.map(|p| p.full_duration_ms),
        Some(Some(200_000))
    );
    assert_eq!(item.unknown_fields, ["vendor_score"]);
    assert_eq!(
        meta.ext.as_deref(),
        Some(r#"{"bpm":"fast","vendor_id":"x","vendor_score":9}"#)
    );
}

#[test]
fn items_are_account_scoped_unless_the_plugin_says_public() {
    let unmarked = parse(json!({"native": "t1", "kind": "track", "title": "A"}));
    let public = parse(json!({"native": "t2", "kind": "track", "title": "B", "scope": "public"}));
    assert_eq!(unmarked.scope, SnapshotScope::Account);
    assert_eq!(public.scope, SnapshotScope::Public);
}

#[test]
fn only_an_explicit_true_marks_an_item_archivable() {
    let unmarked = parse(json!({"native": "t1", "kind": "track", "title": "A"}));
    let marked = parse(json!({"native": "t2", "kind": "track", "title": "B", "archivable": true}));
    let sloppy = parse(json!({"native": "t3", "kind": "track", "title": "C", "archivable": "yes"}));
    assert!(!unmarked.snapshot.archivable);
    assert!(marked.snapshot.archivable);
    assert!(!sloppy.snapshot.archivable);
    assert_eq!(
        sloppy.snapshot.meta.ext.as_deref(),
        Some(r#"{"archivable":"yes"}"#)
    );
}

fn rpc(status: u16, message: &str) -> String {
    PluginFailure::RpcError {
        remote_code: "x".to_owned(),
        status,
        message: message.to_owned(),
        retryable: false,
    }
    .boxed()
    .public_message()
    .to_owned()
}

#[test]
fn plugin_messages_reach_users_only_for_client_errors_without_leaky_content() {
    let generic = "The music provider returned an error.";
    assert_eq!(rpc(403, "Track is region locked"), "Track is region locked");
    assert_eq!(rpc(500, "Track is region locked"), generic);
    assert_eq!(rpc(403, "see https://api.example/x"), generic);
    assert_eq!(rpc(404, r#"{"token":"abc"}"#), generic);
    assert_eq!(rpc(409, "line\nbreak"), generic);
}
