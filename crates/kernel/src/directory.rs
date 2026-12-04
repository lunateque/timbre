//! The directory of users and their devices: what another module may read
//! about accounts without knowing how they are stored or verified.
//!
//! Secrets and digests are not part of this contract and never will be: the
//! module that owns users keeps them, and everything else only ever learns
//! who exists, what they may do, and which devices they issued.

use crate::identity::{Permission, UserName};
use crate::media::TargetCodec;
use crate::{Ctx, Fallible, Page, PageRequest, Port};
use std::time::SystemTime;

/// A user as the directory shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryUser {
    /// The canonical account name.
    pub name: UserName,
    /// Whether the account holds every permission declared at check time.
    pub admin: bool,
    /// The permissions in effect, already including an admin's full set, in
    /// declaration order for an admin and alphabetical otherwise.
    pub permissions: Vec<Permission>,
    /// When the account was created.
    pub created: SystemTime,
}

/// One device of a user; never its secret, and never the digest of one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryDevice {
    /// The opaque device id, as `DeviceIssued` and `DeviceRevoked` carry it.
    pub id: String,
    /// Non-secret lookup prefix of the device's current active secret; rotates
    /// whenever the device secret is reissued.
    pub key_prefix: String,
    /// The label its owner recognizes it by.
    pub label: String,
    /// When the device was issued.
    pub created: SystemTime,
    /// When a request last presented its secret, as far as the owner has
    /// recorded it (recording is throttled, so this lags by up to a minute).
    pub last_used: Option<SystemTime>,
    /// The client address of that last use.
    pub last_client: Option<String>,
    /// When the device stops being accepted, when it expires at all.
    pub expires: Option<SystemTime>,
    /// How its streams are shaped when its client leaves bitrate or format
    /// unset.
    pub stream: StreamProfile,
}

/// What a stream is served as when no client parameter decides it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamFormat {
    /// The original file, whatever a bitrate cap says.
    Raw,
    /// A transcode to this codec.
    Transcode(TargetCodec),
}

impl StreamFormat {
    /// `raw` or a codec label [`TargetCodec::parse`] accepts.
    #[must_use]
    pub fn parse(label: &str) -> Option<Self> {
        if label.eq_ignore_ascii_case("raw") {
            return Some(Self::Raw);
        }
        TargetCodec::parse(label).map(Self::Transcode)
    }

    /// The label [`StreamFormat::parse`] reads back.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Transcode(codec) => codec.codec_name(),
        }
    }
}

/// Stream parameters filled in for a client that sends none: each field
/// stands in for the request parameter of the same meaning when that one is
/// absent, so a profile never overrides what a client asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamProfile {
    /// Stands in for `maxBitRate`.
    pub max_bitrate_kbps: Option<u32>,
    /// Stands in for `format`.
    pub format: Option<StreamFormat>,
}

impl StreamProfile {
    /// The accepted cap range. The top is CD audio: a higher cap would never
    /// transcode anything.
    pub const BITRATE_KBPS: std::ops::RangeInclusive<u32> = 6..=1411;

    /// Each field of `self`, or of `fallback` where `self` leaves it unset.
    /// [`StreamFormat::Raw`] on `self` opts out of `fallback` completely; a
    /// lower tier's `Raw` never overrides a higher tier's explicit bitrate cap.
    #[must_use]
    pub fn or(self, fallback: Self) -> Self {
        if self.format == Some(StreamFormat::Raw) {
            return Self {
                max_bitrate_kbps: None,
                format: Some(StreamFormat::Raw),
            };
        }
        let fallback_format = match fallback.format {
            Some(StreamFormat::Raw) if self.max_bitrate_kbps.is_some() => None,
            other => other,
        };
        Self {
            max_bitrate_kbps: self.max_bitrate_kbps.or(fallback.max_bitrate_kbps),
            format: self.format.or(fallback_format),
        }
    }
}

/// Read access to accounts and their devices. Implementations block on
/// storage, so asynchronous callers go through
/// [`Ctx::blocking`](crate::Ctx::blocking). Every paging method serves at
/// most [`MAX_PAGE_LIMIT`](crate::MAX_PAGE_LIMIT) items and refuses a larger
/// `limit` with `kernel.page_too_large`. Follow the next cursor even if a
/// page is short: invalid stored account names are skipped. Concurrent
/// inserts or deletes can shift later offset pages.
pub trait Directory: Port {
    /// The users, alphabetically by name.
    ///
    /// # Errors
    ///
    /// The provider's failure when the page cannot be read or `limit` is
    /// above the cap.
    fn users(&self, ctx: &Ctx, page: PageRequest<'_>) -> Fallible<Page<DirectoryUser>>;

    /// One user by canonical name, `None` when there is no such account.
    /// An account whose stored name cannot identify it is treated as absent.
    ///
    /// # Errors
    ///
    /// The provider's failure when the account cannot be read.
    fn user(&self, ctx: &Ctx, name: &UserName) -> Fallible<Option<DirectoryUser>>;

    /// The devices of one user, oldest first.
    ///
    /// # Errors
    ///
    /// The provider's failure when the user is unknown, the page cannot be
    /// read, or `limit` is above the cap.
    fn devices(
        &self,
        ctx: &Ctx,
        user: &UserName,
        page: PageRequest<'_>,
    ) -> Fallible<Page<DirectoryDevice>>;

    /// Who a device belongs to, `None` when it is absent or its owner's
    /// stored name cannot identify a user.
    ///
    /// # Errors
    ///
    /// The provider's failure when the lookup cannot be made.
    fn owner_of_device(&self, ctx: &Ctx, device: &str) -> Fallible<Option<UserName>>;

    /// One device by id, `None` when it is absent.
    ///
    /// # Errors
    ///
    /// The provider's failure when the lookup cannot be made.
    fn device(&self, ctx: &Ctx, device: &str) -> Fallible<Option<DirectoryDevice>>;
}

/// Narrow write port for revoking an issued device without exposing secret
/// issuance or broader account administration.
///
/// Implementations block on storage, so asynchronous callers go through
/// [`Ctx::blocking`](crate::Ctx::blocking).
pub trait DeviceControl: Port {
    /// Revoke `device_id` belonging to `user`.
    ///
    /// Fails closed when [`Ctx::principal`](crate::Ctx::principal) is absent:
    /// an authenticated principal must either match `user` or hold the auth
    /// admin permission, otherwise the call fails with a forbidden error
    /// (`403`). Malformed, absent, or foreign-owned device ids fail as not
    /// found (`404`).
    ///
    /// # Errors
    ///
    /// Returns a failure when the caller is unauthenticated or forbidden, the
    /// device does not exist for `user`, or storage fails.
    fn revoke_device(&self, ctx: &Ctx, user: &UserName, device_id: &str) -> Fallible;
}
