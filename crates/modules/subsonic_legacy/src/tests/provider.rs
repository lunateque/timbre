//! Tests for encrypted device secret lifecycle, credential verification,
//! constant-time work, directory expiry checks, and key file validation.

use super::build_harness;
use super::fakes::FakeDirectory;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use timbre_edge_crypto::AeadKey;
use timbre_edge_sqlite::SharedDatabase;
use timbre_edge_subsonic::{LEGACY_TOKEN_SCHEME, LISTEN};
use timbre_kernel::credential::{AuthOutcome, Credential, RejectReason};
use timbre_kernel::signals::{DeviceIssued, DeviceRevoked, UserAdded, UserRemoved};
use timbre_kernel::{Secret, block_on};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// RFC 1321 / Subsonic reference vector: `md5("sesame" + "c19b2d")`.
const SESAME_SALT: &str = "c19b2d";
const SESAME_MD5_LOWER: &str = "26719a1196d2a940705a59634eb18eab";
const SESAME_MD5_UPPER: &str = "26719A1196D2A940705A59634EB18EAB";
const SESAME_ENC: &str = "enc:736573616d65";

/// Second RFC 1321 reference vector: `md5("message " + "digest")`.
const REISSUED_SECRET: &str = "message ";
const REISSUED_SALT: &str = "digest";
const REISSUED_MD5: &str = "f96b697d7cb7938d525a2f31aaf161d0";

fn token_cred(user: &str, token: &str, salt: &str) -> Credential {
    Credential::Scheme {
        name: LEGACY_TOKEN_SCHEME,
        user: user.to_owned(),
        fields: vec![
            ("t".to_owned(), Secret::new(token.to_owned())),
            ("s".to_owned(), Secret::new(salt.to_owned())),
        ],
    }
}

fn password_cred(user: &str, secret: &str) -> Credential {
    Credential::Password {
        user: user.to_owned(),
        secret: Secret::new(secret.to_owned()),
    }
}

#[test]
fn device_issued_verifies_password_enc_and_md5_token_and_cleans_up() {
    let dir = Arc::new(FakeDirectory::new());
    let alice = dir.add_user("alice", vec![LISTEN]);
    dir.add_device(&alice, "dev-1", None);
    dir.add_device(&alice, "dev-2", None);

    let harness = build_harness(
        "provider-lifecycle",
        "",
        Some(Arc::clone(&dir) as _),
        None,
        None,
    );
    let ctx = harness.ctx();

    // Issuing a device seals its secret and lazily creates the key file.
    ctx.publish(&DeviceIssued {
        device: "dev-1".to_owned(),
        key_prefix: "pfx-dev-1".to_owned(),
        label: "Phone".to_owned(),
        user: alice.clone(),
        secret: Secret::new("sesame".to_owned()),
    });
    assert!(harness.key_path().is_file(), "key file created on demand");

    // Stored database blob must not contain the plaintext secret.
    let shared = ctx.resource::<SharedDatabase>().expect("db");
    let raw_cipher: Vec<u8> = shared
        .get(&ctx)
        .expect("open db")
        .read(|sql| {
            Ok(sql
                .query_row(
                    "SELECT ciphertext FROM subsonic_legacy_secrets WHERE device_id = ?1",
                    ["dev-1"],
                    |row| row.get(0),
                )
                .expect("stored row"))
        })
        .expect("read ciphertext");
    assert!(
        !raw_cipher.windows(6).any(|w| w == b"sesame"),
        "stored secret must be encrypted at rest"
    );

    // Plaintext password, enc:<hex>, lowercase MD5 token, and uppercase MD5 token all verify.
    let plain = block_on(ctx.authenticate(password_cred("alice", "sesame"), LOOPBACK));
    assert!(
        matches!(plain, AuthOutcome::Recognized(ref id) if id.user == alice && id.permissions == vec![LISTEN])
    );

    let enc = block_on(ctx.authenticate(password_cred("Alice", SESAME_ENC), LOOPBACK));
    assert!(matches!(enc, AuthOutcome::Recognized(ref id) if id.user == alice));

    let tok_lower =
        block_on(ctx.authenticate(token_cred("alice", SESAME_MD5_LOWER, SESAME_SALT), LOOPBACK));
    assert!(matches!(tok_lower, AuthOutcome::Recognized(ref id) if id.user == alice));

    let tok_upper =
        block_on(ctx.authenticate(token_cred("alice", SESAME_MD5_UPPER, SESAME_SALT), LOOPBACK));
    assert!(matches!(tok_upper, AuthOutcome::Recognized(ref id) if id.user == alice));

    // Wrong password, malformed enc:, bad token hex, overlong salt, empty
    // password, CVE-2025-27112 empty-secret unknown-user MD5, and unknown user
    // all reject while performing >= MIN_CRYPTO_WORK operations each.
    let state = crate::state(&ctx).expect("state");
    let before = state.module().work().counts();
    let empty_salt_md5 = "0cc175b9c0f1b6a831c399e269772661"; // md5("" + "a")
    for bad in [
        password_cred("alice", "wrong"),
        password_cred("alice", ""),
        password_cred("alice", "enc:"),
        password_cred("alice", "enc:zz"),
        password_cred("nobody", "sesame"),
        token_cred("alice", "not-32-hex", SESAME_SALT),
        token_cred("alice", SESAME_MD5_LOWER, &"x".repeat(257)),
        token_cred("nobody", SESAME_MD5_LOWER, SESAME_SALT),
        token_cred("nobody", empty_salt_md5, "a"),
    ] {
        assert_eq!(
            block_on(ctx.authenticate(bad, LOOPBACK)),
            AuthOutcome::Rejected(RejectReason::Invalid)
        );
    }
    let after = state.module().work().counts();
    assert!(
        after.0 >= before.0 + 36 && after.1 >= before.1 + 36,
        "unknown users and malformed inputs must perform padded crypto work"
    );

    // Reissuing the same device id replaces its encrypted copy; rotating the
    // live prefix in Directory without a signal immediately rejects the stale copy.
    ctx.publish(&DeviceIssued {
        device: "dev-1".to_owned(),
        key_prefix: "pfx-dev-1".to_owned(),
        label: "Phone".to_owned(),
        user: alice.clone(),
        secret: Secret::new(REISSUED_SECRET.to_owned()),
    });
    assert_eq!(
        block_on(ctx.authenticate(password_cred("alice", "sesame"), LOOPBACK)),
        AuthOutcome::Rejected(RejectReason::Invalid)
    );
    assert!(matches!(
        block_on(ctx.authenticate(token_cred("alice", REISSUED_MD5, REISSUED_SALT), LOOPBACK)),
        AuthOutcome::Recognized(_)
    ));
    dir.set_device_prefix(&alice, "dev-1", "pfx-rotated-offline");
    assert_eq!(
        block_on(ctx.authenticate(token_cred("alice", REISSUED_MD5, REISSUED_SALT), LOOPBACK)),
        AuthOutcome::Rejected(RejectReason::Invalid)
    );
}

#[test]
fn revoke_user_removed_and_user_added_delete_stored_secrets() {
    let dir = Arc::new(FakeDirectory::new());
    let alice = dir.add_user("alice", vec![LISTEN]);
    dir.add_device(&alice, "dev-1", None);
    dir.add_device(&alice, "dev-2", None);

    let harness = build_harness("provider-cleanup", "", Some(dir), None, None);
    let ctx = harness.ctx();
    ctx.publish(&DeviceIssued {
        device: "dev-1".to_owned(),
        key_prefix: "pfx-dev-1".to_owned(),
        label: "Phone".to_owned(),
        user: alice.clone(),
        secret: Secret::new(REISSUED_SECRET.to_owned()),
    });
    ctx.publish(&DeviceRevoked {
        device: "dev-1".to_owned(),
        user: alice.clone(),
    });
    assert_eq!(
        block_on(ctx.authenticate(token_cred("alice", REISSUED_MD5, REISSUED_SALT), LOOPBACK)),
        AuthOutcome::Rejected(RejectReason::Invalid)
    );

    ctx.publish(&DeviceIssued {
        device: "dev-2".to_owned(),
        key_prefix: "pfx-dev-2".to_owned(),
        label: "Laptop".to_owned(),
        user: alice.clone(),
        secret: Secret::new("sesame".to_owned()),
    });
    ctx.publish(&UserRemoved {
        user: alice.clone(),
    });
    assert_eq!(
        block_on(ctx.authenticate(password_cred("alice", "sesame"), LOOPBACK)),
        AuthOutcome::Rejected(RejectReason::Invalid)
    );

    ctx.publish(&DeviceIssued {
        device: "dev-2".to_owned(),
        key_prefix: "pfx-dev-2".to_owned(),
        label: "Laptop".to_owned(),
        user: alice.clone(),
        secret: Secret::new("sesame".to_owned()),
    });
    ctx.publish(&UserAdded { user: alice });
    assert_eq!(
        block_on(ctx.authenticate(password_cred("alice", "sesame"), LOOPBACK)),
        AuthOutcome::Rejected(RejectReason::Invalid)
    );
}

#[test]
fn expired_device_missing_directory_and_undecryptable_key_rotation() {
    let dir = Arc::new(FakeDirectory::new());
    let alice = dir.add_user("alice", vec![LISTEN]);
    let future = SystemTime::now() + Duration::from_secs(3600);
    dir.add_device(&alice, "dev-exp", Some(future));

    let harness = build_harness(
        "provider-expiry",
        "",
        Some(Arc::clone(&dir) as _),
        None,
        None,
    );
    let ctx = harness.ctx();
    ctx.publish(&DeviceIssued {
        device: "dev-exp".to_owned(),
        key_prefix: "pfx-dev-exp".to_owned(),
        label: "Tablet".to_owned(),
        user: alice.clone(),
        secret: Secret::new("sesame".to_owned()),
    });

    // Live unexpired device succeeds.
    assert!(matches!(
        block_on(ctx.authenticate(password_cred("alice", "sesame"), LOOPBACK)),
        AuthOutcome::Recognized(_)
    ));

    // Expire the device in Directory -> Rejected(Disabled).
    dir.set_device_expiry(&alice, "dev-exp", Some(UNIX_EPOCH + Duration::from_secs(1)));
    assert_eq!(
        block_on(ctx.authenticate(password_cred("alice", "sesame"), LOOPBACK)),
        AuthOutcome::Rejected(RejectReason::Disabled)
    );

    // Restore device expiry, then rotate key file on disk and clear the cached key.
    dir.set_device_expiry(&alice, "dev-exp", None);
    let new_key = AeadKey::generate().expect("generate replacement key");
    std::fs::write(
        harness.key_path(),
        format!("{}\n", new_key.to_hex().expose()),
    )
    .expect("rotate key");
    crate::state(&ctx)
        .expect("state")
        .module()
        .clear_cached_key();

    // Two failed attempts against the undecryptable row must log copy_undecryptable only once.
    for _ in 0..2 {
        assert_eq!(
            block_on(ctx.authenticate(password_cred("alice", "sesame"), LOOPBACK)),
            AuthOutcome::Rejected(RejectReason::Invalid)
        );
    }
    assert!(harness.kernel.flush_log());
    let lines = harness.logs.lines_for("subsonic_legacy.copy_undecryptable");
    assert_eq!(
        lines.len(),
        1,
        "copy_undecryptable must be logged once per device, got: {lines:?}"
    );

    // Without Directory registered at all, even a decryptable match must reject.
    let no_dir = build_harness("provider-no-dir", "", None, None, None);
    let no_dir_ctx = no_dir.ctx();
    no_dir_ctx.publish(&DeviceIssued {
        device: "dev-1".to_owned(),
        key_prefix: "pfx-dev-1".to_owned(),
        label: "Phone".to_owned(),
        user: alice,
        secret: Secret::new("sesame".to_owned()),
    });
    assert_eq!(
        block_on(no_dir_ctx.authenticate(password_cred("alice", "sesame"), LOOPBACK)),
        AuthOutcome::Rejected(RejectReason::Invalid)
    );
}
