//! System, user, scan, and catch-all unsupported OpenSubsonic endpoints.

use crate::log_events::ACCESS_DENIED;
use crate::support::{SubsonicError, actor, blocking_payload};
use timbre_edge_subsonic::error;
use timbre_edge_subsonic::format::{respond, respond_error};
use timbre_edge_subsonic::model::{
    ExtensionWire, LicenseWire, Payload, ScanStatusWire, TokenInfoWire, UserWire, UsersWire,
};
use timbre_edge_subsonic::params;
use timbre_edge_subsonic::time::format_rfc3339;
use timbre_kernel::activity::Activity;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::credential::CredentialKind;
use timbre_kernel::directory::{Directory, DirectoryUser};
use timbre_kernel::folders::Folders;
use timbre_kernel::http::{Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::media::Media;
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest, log};

pub(crate) fn ping(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move { Ok(respond(&ctx, &req, Payload::Empty)) })
}

pub(crate) fn get_license(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        Ok(respond(
            &ctx,
            &req,
            Payload::License(LicenseWire { valid: true }),
        ))
    })
}

pub(crate) fn get_extensions(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let mut exts = Vec::new();
        if ctx.has_credential_provider(CredentialKind::ApiKey) {
            exts.push(ExtensionWire {
                name: "apiKeyAuthentication".to_owned(),
                versions: vec![1],
            });
        }
        exts.push(ExtensionWire {
            name: "formPost".to_owned(),
            versions: vec![1],
        });
        let has_catalog = ctx.ports().get::<dyn Catalog>().is_some();
        if has_catalog {
            exts.push(ExtensionWire {
                name: "songLyrics".to_owned(),
                versions: vec![1],
            });
        }
        if has_catalog && ctx.ports().get::<dyn Media>().is_some() {
            exts.push(ExtensionWire {
                name: "transcodeOffset".to_owned(),
                versions: vec![1],
            });
            exts.push(ExtensionWire {
                name: "transcoding".to_owned(),
                versions: vec![1],
            });
        }
        if ctx.ports().get::<dyn Activity>().is_some() {
            exts.push(ExtensionWire {
                name: "indexBasedQueue".to_owned(),
                versions: vec![1],
            });
        }
        Ok(respond(&ctx, &req, Payload::OpenSubsonicExtensions(exts)))
    })
}

pub(crate) fn token_info(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(user) = actor(&ctx) else {
            return Ok(respond_error(
                &ctx,
                &req,
                error::INVALID_API_KEY,
                "Invalid API key.",
            ));
        };
        Ok(respond(
            &ctx,
            &req,
            Payload::TokenInfo(TokenInfoWire {
                username: user.to_string(),
            }),
        ))
    })
}

pub(crate) fn get_user(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let caller_name = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let dir = ctx
            .ports()
            .get::<dyn Directory>()
            .ok_or_else(SubsonicError::unavailable)?;
        let caller = dir
            .user(ctx, &caller_name)?
            .ok_or_else(SubsonicError::forbidden)?;
        let target_name = match params::opt_str(req, "username") {
            Some(raw) => match UserName::normalize(raw) {
                Ok(name) => name,
                Err(_) if !caller.admin => {
                    log!(
                        ctx,
                        warn,
                        ACCESS_DENIED,
                        user = caller_name.as_str(),
                        endpoint = "getUser"
                    );
                    return Err(SubsonicError::forbidden());
                }
                Err(_) => return Err(SubsonicError::not_found()),
            },
            None => caller_name.clone(),
        };
        if target_name != caller_name && !caller.admin {
            log!(
                ctx,
                warn,
                ACCESS_DENIED,
                user = caller_name.as_str(),
                endpoint = "getUser"
            );
            return Err(SubsonicError::forbidden());
        }
        let target = if target_name == caller_name {
            caller
        } else {
            dir.user(ctx, &target_name)?
                .ok_or_else(SubsonicError::not_found)?
        };
        let folders = folder_ids(ctx)?;
        Ok(Payload::User(user_wire(&target, folders)))
    })
}

pub(crate) fn get_users(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let caller_name = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let dir = ctx
            .ports()
            .get::<dyn Directory>()
            .ok_or_else(SubsonicError::unavailable)?;
        let caller = dir
            .user(ctx, &caller_name)?
            .ok_or_else(SubsonicError::forbidden)?;
        if !caller.admin {
            log!(
                ctx,
                warn,
                ACCESS_DENIED,
                user = caller_name.as_str(),
                endpoint = "getUsers"
            );
            return Err(SubsonicError::forbidden());
        }
        let folders = folder_ids(ctx)?;
        let mut users = Vec::new();
        let mut cursor = None;
        for _ in 0..200 {
            let page = dir.users(
                ctx,
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            )?;
            for u in page.items {
                users.push(user_wire(&u, folders.clone()));
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        Ok(Payload::Users(UsersWire { user: users }))
    })
}

pub(crate) fn get_scan_status(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let status = catalog.scan_status(ctx)?;
        Ok(Payload::ScanStatus(scan_wire(status)))
    })
}

pub(crate) fn start_scan(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let full = params::opt_bool(req, "fullScan")
            .map_err(|_| SubsonicError::missing("Invalid fullScan boolean."))?
            .unwrap_or(false);
        let status = catalog.start_scan(ctx, full)?;
        Ok(Payload::ScanStatus(scan_wire(status)))
    })
}

pub(crate) fn unsupported(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        Ok(respond_error(
            &ctx,
            &req,
            error::GENERIC,
            error::NOT_SUPPORTED_MESSAGE,
        ))
    })
}

fn scan_wire(status: timbre_kernel::catalog::ScanStatus) -> ScanStatusWire {
    ScanStatusWire {
        scanning: status.scanning,
        count: status.tracks,
        folder_count: status.folders,
        last_scan: status.finished.map(format_rfc3339),
    }
}

fn folder_ids(ctx: &Ctx) -> Result<Vec<i64>, SubsonicError> {
    let Some(folders) = ctx.ports().get::<dyn Folders>() else {
        return Ok(Vec::new());
    };
    let page = match folders.roots(
        ctx,
        PageRequest {
            limit: MAX_PAGE_LIMIT,
            cursor: None,
        },
    ) {
        Ok(page) => page,
        // `folders` stays registered when `library` is removed and answers 503.
        Err(failure) if failure.status() == 503 => return Ok(Vec::new()),
        Err(failure) => return Err(failure.into()),
    };
    Ok(page
        .items
        .into_iter()
        .filter_map(|r| r.id.parse::<i64>().ok())
        .collect())
}

fn user_wire(user: &DirectoryUser, folder: Vec<i64>) -> UserWire {
    let can_listen = user.admin || user.permissions.contains(&timbre_edge_subsonic::LISTEN);
    UserWire {
        username: user.name.to_string(),
        scrobbling_enabled: can_listen,
        admin_role: user.admin,
        settings_role: user.admin,
        download_role: can_listen,
        upload_role: false,
        playlist_role: can_listen,
        cover_art_role: false,
        comment_role: can_listen,
        podcast_role: false,
        stream_role: can_listen,
        jukebox_role: false,
        share_role: false,
        video_conversion_role: false,
        folder,
    }
}
