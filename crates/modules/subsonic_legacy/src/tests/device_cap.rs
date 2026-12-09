//! Regression tests for the 64-device per-user legacy verification cap.

use super::build_harness;
use super::fakes::FakeDirectory;
use crate::provider::MAX_USER_DEVICES;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use timbre_edge_subsonic::LISTEN;
use timbre_kernel::credential::{AuthOutcome, Credential, RejectReason};
use timbre_kernel::signals::{DeviceIssued, DeviceRevoked};
use timbre_kernel::{Secret, block_on};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn password_cred(user: &str, secret: &str) -> Credential {
    Credential::Password {
        user: user.to_owned(),
        secret: Secret::new(secret.to_owned()),
    }
}

#[test]
fn sixty_fifth_device_is_rejected_without_locking_out_existing_64_and_reissue_still_works() {
    let dir = Arc::new(FakeDirectory::new());
    let alice = dir.add_user("alice", vec![LISTEN]);
    for i in 1..=MAX_USER_DEVICES + 2 {
        dir.add_device(&alice, &format!("dev-{i:02}"), None);
    }

    let harness = build_harness(
        "device-cap-boundary",
        "",
        Some(Arc::clone(&dir) as _),
        None,
        None,
    );
    let ctx = harness.ctx();

    // Fill the user's legacy table to the exact 64-device cap.
    for i in 1..=MAX_USER_DEVICES {
        ctx.publish(&DeviceIssued {
            device: format!("dev-{i:02}"),
            key_prefix: format!("pfx-dev-{i:02}"),
            label: format!("Device {i}"),
            user: alice.clone(),
            secret: Secret::new(format!("secret-{i:02}")),
        });
    }

    // Both the oldest (#1) and newest (#64) devices authenticate cleanly, and
    // each verification performs constant work across all 64 stored rows.
    let state = crate::state(&ctx).expect("state");
    let before = state.module().work().counts();
    let oldest = block_on(ctx.authenticate(password_cred("alice", "secret-01"), LOOPBACK));
    let newest = block_on(ctx.authenticate(password_cred("alice", "secret-64"), LOOPBACK));
    let after = state.module().work().counts();
    assert!(
        matches!(oldest, AuthOutcome::Recognized(ref id) if id.device.as_deref() == Some("dev-01"))
    );
    assert!(
        matches!(newest, AuthOutcome::Recognized(ref id) if id.device.as_deref() == Some("dev-64"))
    );
    let expected_work = u64::try_from(MAX_USER_DEVICES * 2).expect("u64");
    assert_eq!(after.0 - before.0, expected_work);
    assert_eq!(after.1 - before.1, expected_work);

    // Issuing a 65th active device must be refused cleanly without evicting
    // device #1 or any other existing device.
    ctx.publish(&DeviceIssued {
        device: "dev-65".to_owned(),
        key_prefix: "pfx-dev-65".to_owned(),
        label: "Overflow".to_owned(),
        user: alice.clone(),
        secret: Secret::new("secret-65".to_owned()),
    });
    assert!(harness.kernel.flush_log());
    assert_eq!(
        harness
            .logs
            .lines_for("subsonic_legacy.device_cap_reached")
            .len(),
        1
    );
    assert!(
        harness
            .logs
            .lines_for("kernel.handler_failed")
            .iter()
            .any(|line| line.contains("subsonic_legacy.device_limit_reached")),
        "bus must record typed device_limit_reached failure"
    );

    assert_eq!(
        block_on(ctx.authenticate(password_cred("alice", "secret-65"), LOOPBACK)),
        AuthOutcome::Rejected(RejectReason::Invalid),
        "refused 65th device must not be stored"
    );
    assert!(
        matches!(
            block_on(ctx.authenticate(password_cred("alice", "secret-01"), LOOPBACK)),
            AuthOutcome::Recognized(ref id) if id.device.as_deref() == Some("dev-01")
        ),
        "oldest device must stay valid instead of being silently locked out"
    );
    assert!(
        matches!(
            block_on(ctx.authenticate(password_cred("alice", "secret-64"), LOOPBACK)),
            AuthOutcome::Recognized(ref id) if id.device.as_deref() == Some("dev-64")
        ),
        "64th device must stay valid"
    );

    // Reissuing an existing device while at 64 devices updates its secret in place.
    ctx.publish(&DeviceIssued {
        device: "dev-01".to_owned(),
        key_prefix: "pfx-dev-01".to_owned(),
        label: "Device 1".to_owned(),
        user: alice.clone(),
        secret: Secret::new("secret-01-rotated".to_owned()),
    });
    assert_eq!(
        block_on(ctx.authenticate(password_cred("alice", "secret-01"), LOOPBACK)),
        AuthOutcome::Rejected(RejectReason::Invalid)
    );
    assert!(matches!(
        block_on(ctx.authenticate(password_cred("alice", "secret-01-rotated"), LOOPBACK)),
        AuthOutcome::Recognized(ref id) if id.device.as_deref() == Some("dev-01")
    ));
}

#[test]
fn expired_and_revoked_slots_are_reclaimed_at_the_64_device_cap() {
    let dir = Arc::new(FakeDirectory::new());
    let alice = dir.add_user("alice", vec![LISTEN]);
    for i in 1..=MAX_USER_DEVICES + 2 {
        dir.add_device(&alice, &format!("dev-{i:02}"), None);
    }

    let harness = build_harness(
        "device-cap-reclaim",
        "",
        Some(Arc::clone(&dir) as _),
        None,
        None,
    );
    let ctx = harness.ctx();
    for i in 1..=MAX_USER_DEVICES {
        ctx.publish(&DeviceIssued {
            device: format!("dev-{i:02}"),
            key_prefix: format!("pfx-dev-{i:02}"),
            label: format!("Device {i}"),
            user: alice.clone(),
            secret: Secret::new(format!("secret-{i:02}")),
        });
    }

    // Expiring device #1 in Directory lets a subsequent issue reclaim its slot.
    dir.set_device_expiry(&alice, "dev-01", Some(UNIX_EPOCH + Duration::from_secs(1)));
    ctx.publish(&DeviceIssued {
        device: "dev-65".to_owned(),
        key_prefix: "pfx-dev-65".to_owned(),
        label: "Reclaimed".to_owned(),
        user: alice.clone(),
        secret: Secret::new("secret-65".to_owned()),
    });
    assert!(matches!(
        block_on(ctx.authenticate(password_cred("alice", "secret-65"), LOOPBACK)),
        AuthOutcome::Recognized(ref id) if id.device.as_deref() == Some("dev-65")
    ));
    assert!(matches!(
        block_on(ctx.authenticate(password_cred("alice", "secret-02"), LOOPBACK)),
        AuthOutcome::Recognized(ref id) if id.device.as_deref() == Some("dev-02")
    ));

    // Revoking device #2 frees a slot for device #66.
    ctx.publish(&DeviceRevoked {
        device: "dev-02".to_owned(),
        user: alice.clone(),
    });
    ctx.publish(&DeviceIssued {
        device: "dev-66".to_owned(),
        key_prefix: "pfx-dev-66".to_owned(),
        label: "After revoke".to_owned(),
        user: alice,
        secret: Secret::new("secret-66".to_owned()),
    });
    assert!(matches!(
        block_on(ctx.authenticate(password_cred("alice", "secret-66"), LOOPBACK)),
        AuthOutcome::Recognized(ref id) if id.device.as_deref() == Some("dev-66")
    ));
}
