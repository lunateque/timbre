//! Domain port stubs for isolated `timbre-api` behavioral tests.

#![expect(clippy::unwrap_used, reason = "stub failures must abort tests")]

use super::SCAN_PERM;
use super::catalog::StubFailure;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;
use timbre_edge_api::LISTEN;
use timbre_kernel::credential::{Credential, CredentialProvider, RejectReason, Verdict};
use timbre_kernel::directory::{
    DeviceControl, Directory, DirectoryDevice, DirectoryUser, StreamProfile,
};
use timbre_kernel::identity::{Identity, UserName};
use timbre_kernel::{BoxFuture, Ctx, Fallible, Page, PageRequest, Port};

pub(crate) struct StoredDevice {
    pub(crate) owner: UserName,
    pub(crate) device: DirectoryDevice,
    pub(crate) revoked: bool,
}

pub(crate) struct MockDirectory {
    pub(crate) devices: Mutex<HashMap<String, StoredDevice>>,
}

impl MockDirectory {
    pub(crate) fn new() -> Self {
        let mut map = HashMap::new();
        map.insert(
            "dev_alice".to_owned(),
            StoredDevice {
                owner: UserName::normalize("alice").unwrap(),
                device: DirectoryDevice {
                    id: "dev_alice".to_owned(),
                    key_prefix: "tk_al".to_owned(),
                    label: "Desktop".to_owned(),
                    created: UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
                    last_used: None,
                    last_client: None,
                    expires: None,
                    stream: StreamProfile::default(),
                },
                revoked: false,
            },
        );
        map.insert(
            "dev_bob".to_owned(),
            StoredDevice {
                owner: UserName::normalize("bob").unwrap(),
                device: DirectoryDevice {
                    id: "dev_bob".to_owned(),
                    key_prefix: "tk_bo".to_owned(),
                    label: "Phone".to_owned(),
                    created: UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
                    last_used: None,
                    last_client: None,
                    expires: None,
                    stream: StreamProfile {
                        max_bitrate_kbps: Some(128),
                        format: Some(timbre_kernel::directory::StreamFormat::Transcode(
                            timbre_kernel::media::TargetCodec::Aac,
                        )),
                    },
                },
                revoked: false,
            },
        );
        map.insert(
            "dev_raw".to_owned(),
            StoredDevice {
                owner: UserName::normalize("alice").unwrap(),
                device: DirectoryDevice {
                    id: "dev_raw".to_owned(),
                    key_prefix: "tk_rw".to_owned(),
                    label: "DAC".to_owned(),
                    created: UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
                    last_used: None,
                    last_client: None,
                    expires: None,
                    stream: StreamProfile {
                        max_bitrate_kbps: None,
                        format: Some(timbre_kernel::directory::StreamFormat::Raw),
                    },
                },
                revoked: false,
            },
        );
        map.insert(
            "dev_opus".to_owned(),
            StoredDevice {
                owner: UserName::normalize("alice").unwrap(),
                device: DirectoryDevice {
                    id: "dev_opus".to_owned(),
                    key_prefix: "tk_op".to_owned(),
                    label: "Mobile Opus".to_owned(),
                    created: UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
                    last_used: None,
                    last_client: None,
                    expires: None,
                    stream: StreamProfile {
                        max_bitrate_kbps: Some(160),
                        format: Some(timbre_kernel::directory::StreamFormat::Transcode(
                            timbre_kernel::media::TargetCodec::Opus,
                        )),
                    },
                },
                revoked: false,
            },
        );
        Self {
            devices: Mutex::new(map),
        }
    }
}

impl Port for MockDirectory {}

impl Directory for MockDirectory {
    fn users(&self, _: &Ctx, _: PageRequest<'_>) -> Fallible<Page<DirectoryUser>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }

    fn user(&self, _: &Ctx, _: &UserName) -> Fallible<Option<DirectoryUser>> {
        Ok(None)
    }

    fn devices(
        &self,
        _: &Ctx,
        _: &UserName,
        _: PageRequest<'_>,
    ) -> Fallible<Page<DirectoryDevice>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }

    fn owner_of_device(&self, _: &Ctx, device: &str) -> Fallible<Option<UserName>> {
        let guard = self.devices.lock().unwrap();
        Ok(guard
            .get(device)
            .filter(|d| !d.revoked)
            .map(|d| d.owner.clone()))
    }

    fn device(&self, _: &Ctx, device: &str) -> Fallible<Option<DirectoryDevice>> {
        let guard = self.devices.lock().unwrap();
        Ok(guard
            .get(device)
            .filter(|d| !d.revoked)
            .map(|d| d.device.clone()))
    }
}

pub(crate) struct MockDeviceControl {
    pub(crate) directory: Arc<MockDirectory>,
}

impl Port for MockDeviceControl {}

impl DeviceControl for MockDeviceControl {
    fn revoke_device(&self, ctx: &Ctx, user: &UserName, device_id: &str) -> Fallible {
        let Some(p) = ctx.principal() else {
            return Err(StubFailure::forbidden());
        };
        if p.user() != user {
            return Err(StubFailure::forbidden());
        }
        let mut guard = self.directory.devices.lock().unwrap();
        let Some(entry) = guard.get_mut(device_id) else {
            return Err(StubFailure::not_found());
        };
        if entry.revoked || &entry.owner != user {
            return Err(StubFailure::not_found());
        }
        entry.revoked = true;
        Ok(())
    }
}

pub(crate) struct StubProvider {
    directory: Arc<MockDirectory>,
}

impl StubProvider {
    pub(crate) fn new(directory: Arc<MockDirectory>) -> Self {
        Self { directory }
    }
}

impl CredentialProvider for StubProvider {
    fn check(&self, _: Ctx, credential: Credential) -> BoxFuture<Verdict> {
        let dir = Arc::clone(&self.directory);
        Box::pin(async move {
            match credential {
                Credential::ApiKey(key) => {
                    let raw = key.expose();
                    let (user_name, perms, dev_id) = match raw.as_str() {
                        "alice_key" => ("alice", vec![LISTEN, SCAN_PERM], "dev_alice"),
                        "bob_key" => ("bob", vec![LISTEN], "dev_bob"),
                        "raw_key" => ("alice", vec![LISTEN], "dev_raw"),
                        "opus_key" => ("alice", vec![LISTEN], "dev_opus"),
                        // Simulates a buggy provider claiming a foreign device id.
                        "mismatched_dev_key" => ("alice", vec![LISTEN], "dev_bob"),
                        "nolisten_key" => ("charlie", vec![], "dev_alice"),
                        _ => return Verdict::Rejected(RejectReason::Invalid, None),
                    };
                    let active = dir
                        .devices
                        .lock()
                        .unwrap()
                        .get(dev_id)
                        .is_some_and(|d| !d.revoked);
                    if !active {
                        return Verdict::Rejected(RejectReason::Invalid, None);
                    }
                    Verdict::Recognized(Identity {
                        user: UserName::normalize(user_name).unwrap(),
                        permissions: perms,
                        device: Some(dev_id.to_owned()),
                    })
                }
                Credential::Bearer(tok) => match tok.expose().as_str() {
                    "oidc_alice" => Verdict::Recognized(Identity {
                        user: UserName::normalize("alice").unwrap(),
                        permissions: vec![LISTEN, SCAN_PERM],
                        device: None,
                    }),
                    _ => Verdict::Rejected(RejectReason::Invalid, None),
                },
                Credential::Forwarded { user } => match user.as_str() {
                    "alice" => Verdict::Recognized(Identity {
                        user: UserName::normalize("alice").unwrap(),
                        permissions: vec![LISTEN],
                        device: None,
                    }),
                    _ => Verdict::Rejected(RejectReason::Invalid, None),
                },
                _ => Verdict::Rejected(RejectReason::Invalid, None),
            }
        })
    }
}
