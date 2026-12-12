//! Stored plugin settings: sealing, round trip and binding to the provider.

use crate::config::shared_db;
use crate::tests::TempDir;
use crate::vault::Vault;
use std::sync::Arc;
use timbre_edge_sqlite::SharedDatabase;
use timbre_edge_sqlite::rusqlite::params;
use timbre_kernel::entity::ProviderId;
use timbre_kernel::providers::ConfigChange;
use timbre_kernel::{Ctx, Format, LogFilter, Logger, Registry, Resources, Secret, ThreadRuntime};

fn change(key: &str, value: Option<&str>) -> ConfigChange {
    ConfigChange {
        key: key.to_owned(),
        value: value.map(|v| Secret::new(v.to_owned())),
    }
}

fn values(
    vault: &Vault,
    ctx: &Ctx,
    key_path: &std::path::Path,
    id: &ProviderId,
) -> Vec<(String, String)> {
    vault
        .load_settings(ctx, key_path)
        .expect("load")
        .remove(id)
        .map_or_else(Vec::new, |s| {
            s.values
                .into_iter()
                .map(|(k, v)| (k, v.expose().clone()))
                .collect()
        })
}

#[test]
fn settings_are_sealed_bound_to_their_provider_and_survive_a_reload() {
    let dir = TempDir::new("settings");
    let key_path = dir.path().join("providers.key");
    let kernel = Registry::new()
        .module("providers", crate::register)
        .expect("register")
        .finish_with_resources(
            Logger::new(
                LogFilter::parse("error").unwrap_or_default(),
                Format::Json,
                Box::new(timbre_kernel::testing::Shared::default()),
                timbre_kernel::testing::fixed,
            ),
            Arc::new(ThreadRuntime::new()),
            Resources::new()
                .with(Arc::new(SharedDatabase::new(
                    dir.path().join("timbre.db"),
                    |_, _| Ok(()),
                )))
                .expect("db"),
        );
    kernel.check_config().expect("config");
    let ctx = Ctx::root(&kernel);
    let vault = Vault::default();
    let demo = ProviderId::parse("demo").expect("demo");
    let other = ProviderId::parse("other").expect("other");

    vault
        .store_settings(
            &ctx,
            &key_path,
            &demo,
            &[
                change("TIMBRE_SECRET", Some("s3cret-value")),
                change("TIMBRE_REGION", Some("kz")),
            ],
        )
        .expect("store");
    vault
        .store_settings(
            &ctx,
            &key_path,
            &demo,
            &[change("TIMBRE_SECRET", Some("rotated"))],
        )
        .expect("rotate");
    Vault::store_enabled(&ctx, &demo, false).expect("switch");

    let fresh = Vault::default();
    assert_eq!(
        values(&fresh, &ctx, &key_path, &demo),
        [
            ("TIMBRE_REGION".to_owned(), "kz".to_owned()),
            ("TIMBRE_SECRET".to_owned(), "rotated".to_owned()),
        ]
    );
    assert_eq!(
        fresh
            .load_settings(&ctx, &key_path)
            .expect("load")
            .get(&demo)
            .and_then(|s| s.enabled),
        Some(false)
    );

    let shared = shared_db(&ctx).expect("db");
    let db = shared.get(&ctx).expect("open");
    let blobs: Vec<Vec<u8>> = db
        .read(|sql| {
            let mut stmt = sql
                .prepare("SELECT secret_blob FROM providers_secret")
                .map_err(|_| crate::failures::ProvidersFailure::NotConfigured.boxed())?;
            let rows = stmt
                .query_map([], |r| r.get(0))
                .map_err(|_| crate::failures::ProvidersFailure::NotConfigured.boxed())?;
            Ok(rows.filter_map(Result::ok).collect())
        })
        .expect("blobs");
    assert_eq!(blobs.len(), 2);
    for blob in &blobs {
        for plain in [&b"rotated"[..], b"kz", b"s3cret-value"] {
            assert!(!blob.windows(plain.len()).any(|w| w == plain));
        }
    }

    // A row copied to another provider does not open under that provider.
    db.write(|tx| {
        tx.execute(
            "INSERT INTO providers_secret (provider, key_name, version, secret_blob, updated_at_ms)
             SELECT ?1, key_name, version, secret_blob, updated_at_ms FROM providers_secret WHERE provider = ?2 AND key_name = 'TIMBRE_SECRET'",
            params![other.as_str(), demo.as_str()],
        )
        .map_err(|_| crate::failures::ProvidersFailure::NotConfigured.boxed())?;
        Ok(())
    })
    .expect("copy");
    assert_eq!(values(&fresh, &ctx, &key_path, &other), Vec::new());

    vault
        .store_settings(&ctx, &key_path, &demo, &[change("TIMBRE_SECRET", None)])
        .expect("delete");
    assert_eq!(
        values(&Vault::default(), &ctx, &key_path, &demo),
        [("TIMBRE_REGION".to_owned(), "kz".to_owned())]
    );
}
