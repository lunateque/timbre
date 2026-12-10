//! Pure, deterministic effective-delivery computation shared by server request
//! paths and client-side provider status evaluation.
//!
//! `NoAccount`, `ProviderDegraded`, and `DrmUnsupported` are runtime conditions
//! derived per request from [`AccountView`] and client DRM support; they are
//! never stored in SQLite or emitted as stale `entities` sync revisions.

use super::{Delivery, ProviderId, SourceLinkInfo, Unavailability};
use crate::providers::ProviderHealth;

/// Live status of one configured external provider for a specific user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderAccountState {
    /// Configured external provider identifier.
    pub provider: ProviderId,
    /// Current runtime supervisor health.
    pub health: ProviderHealth,
    /// Whether the user has a linked account in the vault.
    pub linked: bool,
    /// Whether playback on this provider requires a linked user account.
    pub requires_account: bool,
}

/// Synchronous, memory-only snapshot of a user's linked accounts and live
/// provider supervisor health returned by [`Providers::account_view`](crate::providers::Providers::account_view).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountView {
    /// Live states for every configured external provider.
    pub providers: Vec<ProviderAccountState>,
}

impl AccountView {
    /// Look up one provider's runtime state for this user.
    #[must_use]
    pub fn get(&self, provider: &ProviderId) -> Option<&ProviderAccountState> {
        self.providers
            .iter()
            .find(|entry| &entry.provider == provider)
    }
}

/// Compute the best currently playable [`Delivery`] for an entity's linked
/// sources under `accounts`, client `drm_enabled`, and any persisted upstream
/// content unavailability (`NotFound` / `GeoRestricted`).
///
/// Priority order (highest wins):
/// `local Bytes > remote Bytes > Timed > ClientDrm`.
///
/// # Errors
/// Returns the most actionable [`Unavailability`] reason when no strong source
/// can currently be played.
pub fn effective_delivery(
    sources: &[SourceLinkInfo],
    accounts: &AccountView,
    drm_enabled: bool,
    persisted_unavailable: Option<Unavailability>,
) -> Result<Delivery, Unavailability> {
    let mut best: Option<(u8, Delivery)> = None;
    let mut saw_no_account = false;
    let mut saw_drm_unsupported = false;
    let mut saw_degraded = false;

    for link in sources {
        if !link.origin.is_strong() {
            continue;
        }
        if link.source.is_local() {
            let delivery = Delivery::Bytes;
            let rank = delivery.rank(true);
            if best.is_none_or(|(best_rank, _)| rank > best_rank) {
                best = Some((rank, delivery));
            }
            continue;
        }
        if matches!(
            persisted_unavailable,
            Some(Unavailability::NotFound | Unavailability::GeoRestricted)
        ) {
            continue;
        }
        let Some(provider) = link.source.provider() else {
            continue;
        };
        let Some(state) = accounts.get(provider) else {
            saw_degraded = true;
            continue;
        };
        if state.health != ProviderHealth::Ready {
            saw_degraded = true;
            continue;
        }
        if state.requires_account && !state.linked {
            saw_no_account = true;
            continue;
        }
        if link.delivery == Delivery::ClientDrm && !drm_enabled {
            saw_drm_unsupported = true;
            continue;
        }
        let rank = link.delivery.rank(false);
        if best.is_none_or(|(best_rank, _)| rank > best_rank) {
            best = Some((rank, link.delivery));
        }
    }

    if let Some((_, delivery)) = best {
        return Ok(delivery);
    }
    if let Some(reason) = persisted_unavailable {
        return Err(reason);
    }
    if saw_no_account {
        return Err(Unavailability::NoAccount);
    }
    if saw_drm_unsupported {
        return Err(Unavailability::DrmUnsupported);
    }
    if saw_degraded {
        return Err(Unavailability::ProviderDegraded);
    }
    Err(Unavailability::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::{EntitySource, LinkOrigin, NativeId};

    fn link(source: EntitySource, delivery: Delivery, origin: LinkOrigin) -> SourceLinkInfo {
        SourceLinkInfo {
            source,
            native: NativeId::parse_remote("track1").expect("native"),
            delivery,
            origin,
            confidence: 100,
            quality_hint: None,
        }
    }

    #[test]
    fn effective_delivery_ranks_sources_and_derives_runtime_unavailability() {
        let spotify = ProviderId::parse("sp").expect("sp");
        let soundcloud = ProviderId::parse("sc").expect("sc");
        let apple = ProviderId::parse("am").expect("am");

        let view = AccountView {
            providers: vec![
                ProviderAccountState {
                    provider: spotify.clone(),
                    health: ProviderHealth::Ready,
                    linked: false,
                    requires_account: true,
                },
                ProviderAccountState {
                    provider: soundcloud.clone(),
                    health: ProviderHealth::Ready,
                    linked: false,
                    requires_account: false,
                },
                ProviderAccountState {
                    provider: apple.clone(),
                    health: ProviderHealth::Ready,
                    linked: true,
                    requires_account: true,
                },
            ],
        };

        // Unlinked account requiring auth yields NoAccount.
        let spotify_only = vec![link(
            EntitySource::Remote(spotify.clone()),
            Delivery::Bytes,
            LinkOrigin::Origin,
        )];
        assert_eq!(
            effective_delivery(&spotify_only, &view, false, None),
            Err(Unavailability::NoAccount)
        );

        // Public provider (`requires_account = false`) plays without linking.
        let soundcloud_only = vec![link(
            EntitySource::Remote(soundcloud.clone()),
            Delivery::Timed,
            LinkOrigin::Origin,
        )];
        assert_eq!(
            effective_delivery(&soundcloud_only, &view, false, None),
            Ok(Delivery::Timed)
        );

        // ClientDrm requires client drm=true; falls back cleanly to DrmUnsupported.
        let apple_only = vec![link(
            EntitySource::Remote(apple.clone()),
            Delivery::ClientDrm,
            LinkOrigin::Origin,
        )];
        assert_eq!(
            effective_delivery(&apple_only, &view, false, None),
            Err(Unavailability::DrmUnsupported)
        );
        assert_eq!(
            effective_delivery(&apple_only, &view, true, None),
            Ok(Delivery::ClientDrm)
        );

        // Local Bytes beats remote Timed and ignores Suggested links.
        let mixed = vec![
            link(
                EntitySource::Remote(soundcloud),
                Delivery::Timed,
                LinkOrigin::Origin,
            ),
            link(EntitySource::Local, Delivery::Bytes, LinkOrigin::User),
            link(
                EntitySource::Remote(spotify),
                Delivery::Bytes,
                LinkOrigin::Suggested,
            ),
        ];
        assert_eq!(
            effective_delivery(&mixed, &view, false, Some(Unavailability::GeoRestricted)),
            Ok(Delivery::Bytes)
        );

        // Persisted upstream GeoRestricted wins over remote-only sources.
        assert_eq!(
            effective_delivery(
                &apple_only,
                &view,
                true,
                Some(Unavailability::GeoRestricted)
            ),
            Err(Unavailability::GeoRestricted)
        );
    }
}
