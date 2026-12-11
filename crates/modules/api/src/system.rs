//! Discovery, auth session, and library scan endpoints.

use crate::support::{ApiError, actor, blocking_response};
use timbre_edge_api::convert::{device_wire, scan_status_wire};
use timbre_edge_api::envelope::{json_ok, json_public, parse_optional_json_mutation};
use timbre_edge_api::model::{CapabilitiesWire, EmptyBody, LogoutWire, MeWire, ScanRequest};
use timbre_edge_api::{PROTOCOL_VERSION, SERVER_VERSION};
use timbre_kernel::activity::Activity;
use timbre_kernel::artwork::Artwork;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::credential::CredentialKind;
use timbre_kernel::directory::{DeviceControl, Directory};
use timbre_kernel::entities::Entities;
use timbre_kernel::folders::Folders;
use timbre_kernel::http::{Request, Response};
use timbre_kernel::media::Media;
use timbre_kernel::playlists::Playlists;
use timbre_kernel::providers::{Providers, RemoteArtwork};
use timbre_kernel::radio::Radio;
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT};

/// `GET /api/v1/capabilities` (public).
pub(crate) fn capabilities(ctx: Ctx, _req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let mut auth_modes = Vec::new();
        if ctx.has_credential_provider(CredentialKind::ApiKey) {
            auth_modes.push("api_key");
        }
        if ctx.has_credential_provider(CredentialKind::Bearer) {
            auth_modes.push("bearer");
        }
        if ctx.has_credential_provider(CredentialKind::Forwarded) {
            auth_modes.push("forwarded");
        }

        let ports = ctx.ports();
        let mut modules = Vec::new();
        if ports.get::<dyn Catalog>().is_some() {
            modules.push("catalog");
        }
        let has_media = ports.get::<dyn Media>().is_some();
        if has_media {
            modules.push("stream");
        }
        if ports.get::<dyn Artwork>().is_some() {
            modules.push("artwork");
        }
        if ports.get::<dyn Folders>().is_some() {
            modules.push("folders");
        }
        if ports.get::<dyn Playlists>().is_some() {
            modules.push("playlists");
        }
        if ports.get::<dyn Activity>().is_some() {
            modules.push("activity");
        }
        if ports.get::<dyn Directory>().is_some() {
            modules.push("directory");
        }
        if ports.get::<dyn DeviceControl>().is_some() {
            modules.push("device_control");
        }
        if ports.get::<dyn Providers>().is_some() {
            modules.push("providers");
        }
        if ports.get::<dyn RemoteArtwork>().is_some() {
            modules.push("remote_artwork");
        }
        if ports.get::<dyn Entities>().is_some() {
            modules.push("entities");
        }
        if ports.get::<dyn Radio>().is_some() {
            modules.push("radio");
        }

        let transcode_codecs = if has_media {
            vec!["opus", "aac", "mp3"]
        } else {
            Vec::new()
        };

        Ok(json_public(&CapabilitiesWire {
            protocol: PROTOCOL_VERSION,
            server_version: SERVER_VERSION,
            auth_modes,
            modules,
            transcode_codecs,
            max_page_limit: MAX_PAGE_LIMIT,
        }))
    })
}

/// `GET /api/v1/auth/me`.
pub(crate) fn me(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, _req| {
        let principal = ctx.principal().ok_or_else(|| {
            ApiError::Wire(timbre_edge_api::failures::WireError::new(
                403,
                timbre_edge_api::failures::FORBIDDEN,
                "Authentication context is missing.",
            ))
        })?;
        let user = principal.user().clone();
        let permissions: Vec<String> = ctx
            .kernel()
            .permissions()
            .iter()
            .filter(|entry| principal.has(entry.permission))
            .map(|entry| entry.permission.as_str().to_owned())
            .collect();
        let device_id = principal.device().map(str::to_owned);
        let directory_port = ctx.ports().get::<dyn Directory>();
        let device = match (device_id.as_deref(), directory_port.as_ref()) {
            (Some(dev_id), Some(directory)) => {
                // Verify ownership before returning device metadata.
                let owner = directory.owner_of_device(ctx, dev_id)?;
                if owner.as_ref() == Some(&user) {
                    directory.device(ctx, dev_id)?.map(device_wire)
                } else {
                    None
                }
            }
            _ => None,
        };
        let can_revoke_device = device_id.is_some()
            && ctx.ports().get::<dyn DeviceControl>().is_some()
            && (directory_port.is_none() || device.is_some());

        Ok(json_ok(&MeWire {
            user: user.as_str().to_owned(),
            permissions,
            device,
            can_revoke_device,
        }))
    })
}

/// `POST /api/v1/auth/logout`.
pub(crate) fn logout(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let _: EmptyBody = parse_optional_json_mutation(req)?;
        let user = actor(ctx)?;
        let Some(dev_id) = ctx.principal().and_then(|p| p.device()).map(str::to_owned) else {
            return Ok(json_ok(&LogoutWire {
                revoked: false,
                device_id: None,
            }));
        };
        let control = ctx
            .ports()
            .get::<dyn DeviceControl>()
            .ok_or_else(|| ApiError::unavailable("Device management is not available."))?;
        control.revoke_device(ctx, &user, &dev_id)?;
        Ok(json_ok(&LogoutWire {
            revoked: true,
            device_id: Some(dev_id),
        }))
    })
}

/// `GET /api/v1/library/scan`.
pub(crate) fn scan_status(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, _req| {
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(|| ApiError::unavailable("Catalog service is not available."))?;
        let status = catalog.scan_status(ctx)?;
        Ok(json_ok(&scan_status_wire(status)))
    })
}

/// `POST /api/v1/library/scan`.
pub(crate) fn start_scan(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let body: ScanRequest = parse_optional_json_mutation(req)?;
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(|| ApiError::unavailable("Catalog service is not available."))?;
        let status = catalog.start_scan(ctx, body.full)?;
        Ok(json_ok(&scan_status_wire(status)))
    })
}
