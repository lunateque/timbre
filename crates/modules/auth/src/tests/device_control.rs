//! Behavioral tests for the `DeviceControl` port: self-revocation, cross-user
//! isolation, IDOR refusal, and admin revocation.

use super::{Fixture, OTHER};
use timbre_kernel::credential::RejectReason;
use timbre_kernel::directory::{DeviceControl, Directory};
use timbre_kernel::identity::UserName;

fn user(name: &str) -> UserName {
    UserName::normalize(name).unwrap()
}

#[test]
fn own_device_revocation_invalidates_key_emits_signal_and_logs() {
    let auth = Fixture::new();
    let secret = auth.device("alice", "phone");
    let device_id = auth.last_device();
    auth.run(&format!("user grant alice {}", OTHER.as_str()))
        .unwrap();

    let alice_ctx = auth.ctx_as_secret(&secret);
    assert_eq!(
        alice_ctx.principal().unwrap().device(),
        Some(device_id.as_str())
    );

    let control = auth.ctx().ports().get::<dyn DeviceControl>().unwrap();
    control
        .revoke_device(&alice_ctx, &user("alice"), &device_id)
        .unwrap();

    assert_eq!(auth.rejection(&secret), RejectReason::Invalid);
    let directory = auth.ctx().ports().get::<dyn Directory>().unwrap();
    assert!(directory.device(auth.ctx(), &device_id).unwrap().is_none());

    let signals = auth.signals();
    assert!(
        signals.contains(&format!("DeviceRevoked device={device_id} user=alice")),
        "expected DeviceRevoked signal, got {signals:?}"
    );
    let logs = auth.log();
    assert!(
        logs.contains("\"event\":\"auth.device_revoked\"") && logs.contains(&device_id),
        "expected auth.device_revoked log, got {logs}"
    );
}

#[test]
fn cross_user_and_idor_revocation_attempts_fail_without_deleting_victim_device() {
    let auth = Fixture::new();
    let alice_secret = auth.device("alice", "laptop");
    let alice_device = auth.last_device();
    let bob_secret = auth.device("bob", "phone");
    auth.run(&format!("user grant bob {}", OTHER.as_str()))
        .unwrap();

    let bob_ctx = auth.ctx_as_secret(&bob_secret);
    let control = auth.ctx().ports().get::<dyn DeviceControl>().unwrap();

    // Bob targeting Alice directly is refused with 403 auth.forbidden.
    let err = control
        .revoke_device(&bob_ctx, &user("alice"), &alice_device)
        .unwrap_err();
    assert_eq!(err.code(), crate::failures::FORBIDDEN);
    assert_eq!(err.status(), 403);

    // Bob targeting his own name with Alice's device id fails with 404 auth.not_found.
    let err = control
        .revoke_device(&bob_ctx, &user("bob"), &alice_device)
        .unwrap_err();
    assert_eq!(err.code(), crate::failures::NOT_FOUND);
    assert_eq!(err.status(), 404);

    // Unknown device id also fails with 404 auth.not_found.
    let err = control
        .revoke_device(&bob_ctx, &user("bob"), "missing-device-id")
        .unwrap_err();
    assert_eq!(err.code(), crate::failures::NOT_FOUND);
    assert_eq!(err.status(), 404);

    // Alice's device key remains valid after every rejected attempt.
    let id = auth.identity(&alice_secret);
    assert_eq!(id.user, user("alice"));
    assert_eq!(id.device.as_deref(), Some(alice_device.as_str()));
}

#[test]
fn admin_principal_can_revoke_another_users_device() {
    let auth = Fixture::new();
    let alice_secret = auth.device("alice", "tablet");
    let alice_device = auth.last_device();
    auth.run("user add root --admin").unwrap();
    let admin_secret = auth.issue("device issue root admin-cli");

    let admin_ctx = auth.ctx_as_secret(&admin_secret);
    let control = auth.ctx().ports().get::<dyn DeviceControl>().unwrap();

    control
        .revoke_device(&admin_ctx, &user("alice"), &alice_device)
        .unwrap();

    assert_eq!(auth.rejection(&alice_secret), RejectReason::Invalid);
    assert!(
        auth.signals()
            .contains(&format!("DeviceRevoked device={alice_device} user=alice"))
    );
}

#[test]
fn unauthenticated_context_is_refused_with_forbidden() {
    let auth = Fixture::new();
    let alice_secret = auth.device("alice", "phone");
    let alice_device = auth.last_device();

    let control = auth.ctx().ports().get::<dyn DeviceControl>().unwrap();
    let err = control
        .revoke_device(auth.ctx(), &user("alice"), &alice_device)
        .unwrap_err();
    assert_eq!(err.code(), crate::failures::FORBIDDEN);
    assert_eq!(err.status(), 403);

    // Alice's device key remains untouched.
    let id = auth.identity(&alice_secret);
    assert_eq!(id.device.as_deref(), Some(alice_device.as_str()));
}

#[test]
fn invalid_and_oversized_device_ids_fail_with_not_found() {
    let auth = Fixture::new();
    let alice_secret = auth.device("alice", "phone");
    auth.run(&format!("user grant alice {}", OTHER.as_str()))
        .unwrap();
    let alice_ctx = auth.ctx_as_secret(&alice_secret);
    let control = auth.ctx().ports().get::<dyn DeviceControl>().unwrap();

    let oversized = "x".repeat(512);
    for bad in ["", "has space", "bad\nid", oversized.as_str()] {
        let err = control
            .revoke_device(&alice_ctx, &user("alice"), bad)
            .unwrap_err();
        assert_eq!(err.code(), crate::failures::NOT_FOUND, "bad={bad:?}");
        assert_eq!(err.status(), 404);
    }
}

#[test]
fn admin_with_mismatched_user_and_device_fails_without_deleting_device() {
    let auth = Fixture::new();
    let alice_secret = auth.device("alice", "laptop");
    let alice_device = auth.last_device();
    auth.run("user add bob").unwrap();
    auth.run("user add root --admin").unwrap();
    let admin_secret = auth.issue("device issue root admin-cli");

    let admin_ctx = auth.ctx_as_secret(&admin_secret);
    let control = auth.ctx().ports().get::<dyn DeviceControl>().unwrap();

    let err = control
        .revoke_device(&admin_ctx, &user("bob"), &alice_device)
        .unwrap_err();
    assert_eq!(err.code(), crate::failures::NOT_FOUND);
    assert_eq!(err.status(), 404);

    let id = auth.identity(&alice_secret);
    assert_eq!(id.user, user("alice"));
    assert_eq!(id.device.as_deref(), Some(alice_device.as_str()));
}
