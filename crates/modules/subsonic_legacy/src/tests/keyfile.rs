//! Key file validation, mode, symlink, and config checks.

use super::{TempDir, build_harness};
use std::sync::Arc;
use timbre_edge_config::Config;
#[cfg(unix)]
use timbre_edge_crypto::AeadKey;
use timbre_kernel::{Format, LogFilter, Logger, Registry, Resources, ThreadRuntime};

#[test]
fn keyfile_refuses_malformed_and_directory_and_empty_config() {
    // Malformed key file fails with subsonic_legacy.key_invalid.
    let bad = build_harness("key-malformed", "", None, None, None);
    std::fs::write(bad.key_path(), "not-a-valid-hex-key\n").expect("write bad key");
    let ctx = bad.ctx();
    let err = crate::state(&ctx)
        .expect("state")
        .module()
        .key(&ctx)
        .err()
        .expect("malformed key must fail");
    assert_eq!(err.code(), crate::failures::KEY_INVALID);

    // Directory at key_file path fails with subsonic_legacy.key_invalid.
    let dir_key = build_harness("key-is-dir", "", None, None, None);
    std::fs::create_dir_all(dir_key.key_path()).expect("mkdir at key path");
    let dir_ctx = dir_key.ctx();
    let err = crate::state(&dir_ctx)
        .expect("state")
        .module()
        .key(&dir_ctx)
        .err()
        .expect("directory key path must fail");
    assert_eq!(err.code(), crate::failures::KEY_INVALID);

    // Empty [subsonic_legacy].key_file is rejected during check_config.
    let tmp = TempDir::new("key-empty-cfg");
    let cfg_path = tmp.path().join("timbre.toml");
    std::fs::write(&cfg_path, "[subsonic_legacy]\nkey_file = \"   \"\n").expect("write cfg");
    let config = Config::load(Some(&cfg_path)).expect("load cfg");
    let registry = Registry::new()
        .module("subsonic_legacy", crate::register)
        .expect("register");
    let resources = Resources::new()
        .with(Arc::new(config))
        .expect("config resource");
    let kernel = registry.finish_with_resources(
        Logger::new(
            LogFilter::default(),
            Format::Json,
            Box::new(Vec::<u8>::new()),
            timbre_kernel::testing::fixed,
        ),
        Arc::new(ThreadRuntime::new()),
        resources,
    );
    let cfg_err = kernel.check_config().expect_err("empty key_file fails");
    assert_eq!(cfg_err.code(), crate::failures::INVALID_CONFIG);
}

#[cfg(unix)]
#[test]
fn unix_keyfile_mode_symlink_and_permissive_warning() {
    use std::os::unix::fs::PermissionsExt;

    // Newly generated key file has mode 0o600.
    let fresh = build_harness("unix-key-mode", "", None, None, None);
    let ctx = fresh.ctx();
    crate::state(&ctx)
        .expect("state")
        .module()
        .key(&ctx)
        .expect("create key");
    let mode = std::fs::metadata(fresh.key_path())
        .expect("stat key")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    // Symlink key file is refused with subsonic_legacy.key_invalid.
    let sym = build_harness("unix-key-symlink", "", None, None, None);
    let target = sym.dir.path().join("real.key");
    let key = AeadKey::generate().expect("key");
    std::fs::write(&target, format!("{}\n", key.to_hex().expose())).expect("write target");
    std::os::unix::fs::symlink(&target, sym.key_path()).expect("symlink");
    let sym_ctx = sym.ctx();
    let err = crate::state(&sym_ctx)
        .expect("state")
        .module()
        .key(&sym_ctx)
        .err()
        .expect("symlink must be refused");
    assert_eq!(err.code(), crate::failures::KEY_INVALID);

    // Pre-existing 0o644 key file logs key_file_permissive once.
    let perm = build_harness("unix-key-permissive", "", None, None, None);
    std::fs::write(perm.key_path(), format!("{}\n", key.to_hex().expose())).expect("write key");
    std::fs::set_permissions(perm.key_path(), std::fs::Permissions::from_mode(0o644))
        .expect("chmod 644");
    let perm_ctx = perm.ctx();
    let module = crate::state(&perm_ctx).expect("state");
    module.module().key(&perm_ctx).expect("load permissive key");
    module.module().clear_cached_key();
    module
        .module()
        .key(&perm_ctx)
        .expect("reload permissive key");
    assert!(perm.kernel.flush_log());
    assert_eq!(
        perm.logs
            .lines_for("subsonic_legacy.key_file_permissive")
            .len(),
        1
    );
}
