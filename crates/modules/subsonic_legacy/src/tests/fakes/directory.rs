use super::slice_page;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use timbre_kernel::directory::{Directory, DirectoryDevice, DirectoryUser, StreamProfile};
use timbre_kernel::identity::{Permission, UserName};
use timbre_kernel::{Ctx, Fallible, Page, PageRequest, Port};

pub(in crate::tests) struct FakeDirectory {
    users: Mutex<HashMap<UserName, DirectoryUser>>,
    devices: Mutex<HashMap<UserName, Vec<DirectoryDevice>>>,
}

impl FakeDirectory {
    pub(in crate::tests) fn new() -> Self {
        Self {
            users: Mutex::new(HashMap::new()),
            devices: Mutex::new(HashMap::new()),
        }
    }

    pub(in crate::tests) fn add_user(&self, name: &str, permissions: Vec<Permission>) -> UserName {
        let canonical = UserName::normalize(name).expect("valid test user");
        self.users.lock().expect("lock").insert(
            canonical.clone(),
            DirectoryUser {
                name: canonical.clone(),
                admin: false,
                permissions,
                created: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            },
        );
        canonical
    }

    pub(in crate::tests) fn add_device(
        &self,
        user: &UserName,
        id: &str,
        expires: Option<SystemTime>,
    ) {
        self.add_device_with_prefix(user, id, &format!("pfx-{id}"), expires);
    }

    pub(in crate::tests) fn add_device_with_prefix(
        &self,
        user: &UserName,
        id: &str,
        key_prefix: &str,
        expires: Option<SystemTime>,
    ) {
        self.devices
            .lock()
            .expect("lock")
            .entry(user.clone())
            .or_default()
            .push(DirectoryDevice {
                id: id.to_owned(),
                key_prefix: key_prefix.to_owned(),
                label: id.to_owned(),
                created: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                last_used: None,
                last_client: None,
                expires,
                stream: StreamProfile::default(),
            });
    }

    pub(in crate::tests) fn set_device_prefix(&self, user: &UserName, id: &str, prefix: &str) {
        if let Some(list) = self.devices.lock().expect("lock").get_mut(user)
            && let Some(device) = list.iter_mut().find(|d| d.id == id)
        {
            device.key_prefix = prefix.to_owned();
        }
    }

    pub(in crate::tests) fn set_device_expiry(
        &self,
        user: &UserName,
        id: &str,
        expires: Option<SystemTime>,
    ) {
        if let Some(list) = self.devices.lock().expect("lock").get_mut(user)
            && let Some(device) = list.iter_mut().find(|d| d.id == id)
        {
            device.expires = expires;
        }
    }
}

impl Port for FakeDirectory {}

impl Directory for FakeDirectory {
    fn users(&self, _ctx: &Ctx, _page: PageRequest<'_>) -> Fallible<Page<DirectoryUser>> {
        Ok(Page {
            items: self.users.lock().expect("lock").values().cloned().collect(),
            next: None,
        })
    }

    fn user(&self, _ctx: &Ctx, name: &UserName) -> Fallible<Option<DirectoryUser>> {
        Ok(self.users.lock().expect("lock").get(name).cloned())
    }

    fn devices(
        &self,
        _ctx: &Ctx,
        user: &UserName,
        page: PageRequest<'_>,
    ) -> Fallible<Page<DirectoryDevice>> {
        let all = self
            .devices
            .lock()
            .expect("lock")
            .get(user)
            .cloned()
            .unwrap_or_default();
        Ok(slice_page(&all, page))
    }

    fn owner_of_device(&self, _ctx: &Ctx, device: &str) -> Fallible<Option<UserName>> {
        for (user, list) in self.devices.lock().expect("lock").iter() {
            if list.iter().any(|d| d.id == device) {
                return Ok(Some(user.clone()));
            }
        }
        Ok(None)
    }

    fn device(&self, _ctx: &Ctx, device: &str) -> Fallible<Option<DirectoryDevice>> {
        let devices = self.devices.lock().expect("lock");
        Ok(devices.values().flatten().find(|d| d.id == device).cloned())
    }
}
