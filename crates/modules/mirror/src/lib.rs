//! Bounded mirror of linked provider libraries: liked tracks and saved
//! playlists of opted-in users are stored as stars and playlists, so clients
//! that only sync the local library see them. Off unless `[mirror].enabled`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod config;
pub mod failures;
pub mod log_events;
mod pass;
mod schedule;
mod store;

use crate::config::{Settings, shared_db};
use crate::failures::MirrorFailure;
use crate::schedule::{PairKey, Schedule};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;
use timbre_kernel::activity::{Activity, ItemKind};
use timbre_kernel::directory::Directory;
use timbre_kernel::entity::ProviderId;
use timbre_kernel::identity::UserName;
use timbre_kernel::playlists::Playlists;
use timbre_kernel::providers::{ProviderHealth, Providers};
use timbre_kernel::signals::{ProviderUnlinked, UserRemoved};
use timbre_kernel::{
    BoxFuture, Ctx, Fallible, IdScope, MAX_PAGE_LIMIT, PageRequest, Port, Registry, log,
    run_periodic,
};

#[derive(Default)]
struct MirrorModule {
    settings: OnceLock<Settings>,
    schedule: Mutex<Schedule>,
}

impl Port for MirrorModule {}

trait MirrorState: Port {
    fn module(&self) -> &MirrorModule;
}

impl MirrorState for MirrorModule {
    fn module(&self) -> &MirrorModule {
        self
    }
}

fn state(ctx: &Ctx) -> Fallible<Arc<dyn MirrorState>> {
    ctx.ports()
        .get::<dyn MirrorState>()
        .ok_or_else(|| MirrorFailure::NotConfigured.boxed())
}

fn settings(ctx: &Ctx) -> Fallible<Settings> {
    state(ctx)?
        .module()
        .settings
        .get()
        .cloned()
        .ok_or_else(|| MirrorFailure::NotConfigured.boxed())
}

fn configure(ctx: &Ctx) -> Fallible {
    let settings = Settings::load(ctx)?;
    let _ = state(ctx)?.module().settings.set(settings);
    Ok(())
}

fn job(ctx: Ctx) -> BoxFuture<Fallible> {
    Box::pin(async move {
        let settings = settings(&ctx)?;
        if !settings.enabled {
            return Ok(());
        }
        let users = settings
            .users
            .as_ref()
            .map_or_else(|| "all".to_owned(), |u| u.len().to_string());
        log!(
            ctx,
            info,
            log_events::STARTED,
            users = users.as_str(),
            max_tracks = settings.max_tracks,
            max_playlists = settings.max_playlists,
            max_playlist_tracks = settings.max_playlist_tracks,
            interval_minutes = settings.interval.as_secs() / 60
        );
        let ctx = ctx.with_id_scope(IdScope::Federated);
        run_periodic(
            &ctx,
            settings.poll,
            settings.poll,
            log_events::ROUND_FAILED,
            round,
        )
        .await
    })
}

/// Every user the mirror covers: the configured list, else every account.
fn candidates(ctx: &Ctx, settings: &Settings) -> Fallible<Vec<UserName>> {
    if let Some(users) = &settings.users {
        return Ok(users.clone());
    }
    let Some(directory) = ctx.ports().get::<dyn Directory>() else {
        return Ok(Vec::new());
    };
    let mut users = Vec::new();
    let mut cursor = None;
    loop {
        let page = directory.users(
            ctx,
            PageRequest {
                limit: MAX_PAGE_LIMIT,
                cursor: cursor.as_ref(),
            },
        )?;
        users.extend(page.items.into_iter().map(|u| u.name));
        cursor = page.next;
        if cursor.is_none() {
            return Ok(users);
        }
    }
}

/// One scheduling round: find the linked, healthy accounts and run the due
/// passes one after another, so at most one provider library is read at a
/// time on the whole server.
fn round(ctx: &Ctx) -> Fallible {
    let settings = settings(ctx)?;
    let Some(providers) = ctx.ports().get::<dyn Providers>() else {
        return Ok(());
    };
    let mut present: Vec<PairKey> = Vec::new();
    for user in candidates(ctx, &settings)? {
        for account in providers.account_view(&user).providers {
            if account.linked && account.health == ProviderHealth::Ready {
                present.push(PairKey {
                    user: user.as_str().to_owned(),
                    provider: account.provider.as_str().to_owned(),
                });
            }
        }
    }
    let holder = state(ctx)?;
    let schedule = &holder.module().schedule;
    let due = lock(schedule).due(&present, Instant::now());
    for key in due {
        let (Ok(user), Ok(provider)) = (
            UserName::normalize(&key.user),
            ProviderId::parse(&key.provider),
        ) else {
            continue;
        };
        run_pass(ctx, &settings, schedule, &key, &user, &provider);
    }
    Ok(())
}

fn lock(schedule: &Mutex<Schedule>) -> std::sync::MutexGuard<'_, Schedule> {
    schedule.lock().unwrap_or_else(PoisonError::into_inner)
}

fn run_pass(
    ctx: &Ctx,
    settings: &Settings,
    schedule: &Mutex<Schedule>,
    key: &PairKey,
    user: &UserName,
    provider: &ProviderId,
) {
    let started = Instant::now();
    log!(
        ctx,
        info,
        log_events::PASS_STARTED,
        user = user.as_str(),
        provider = provider.as_str()
    );
    match pass::run(ctx, settings, user, provider) {
        Ok(tally) => {
            lock(schedule).succeeded(key, Instant::now(), settings.interval);
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            log!(
                ctx,
                info,
                log_events::PASS_FINISHED,
                user = user.as_str(),
                provider = provider.as_str(),
                liked = tally.liked,
                starred = tally.starred,
                unstarred = tally.unstarred,
                playlists = tally.playlists,
                playlists_removed = tally.playlists_removed,
                elapsed_ms = elapsed_ms
            );
        }
        Err(failure) => {
            let (failures, retry) = lock(schedule).failed(key, Instant::now(), settings.interval);
            log!(
                ctx,
                warn,
                log_events::PASS_FAILED,
                user = user.as_str(),
                provider = provider.as_str(),
                code = failure.code().as_str(),
                failures = failures,
                retry_secs = retry.as_secs()
            );
        }
    }
}

/// Take back what the mirror added for an account that was unlinked.
fn clear_pair(ctx: &Ctx, user: &UserName, provider: &str) -> Fallible<(usize, usize)> {
    let db = shared_db(ctx)?;
    let owner = user.as_str();
    let (stars, lists) = db.get(ctx)?.read(|sql| {
        Ok((
            store::stars(sql, owner, provider)?,
            store::playlists(sql, owner, provider)?,
        ))
    })?;
    if let Some(activity) = ctx.ports().get::<dyn Activity>() {
        for chunk in stars.chunks(MAX_PAGE_LIMIT) {
            let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
            activity.unstar(ctx, user, ItemKind::Track, &refs)?;
        }
    }
    if let Some(playlists) = ctx.ports().get::<dyn Playlists>() {
        for (_, id) in &lists {
            pass::delete_playlist(ctx, playlists.as_ref(), user, id)?;
        }
    }
    db.get(ctx)?.write(|sql| {
        store::remove_stars(sql, owner, &stars)?;
        for (remote, _) in &lists {
            store::remove_playlist(sql, owner, remote)?;
        }
        Ok(())
    })?;
    Ok((stars.len(), lists.len()))
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "signature is Handler<ProviderUnlinked>"
)]
fn on_unlinked(ctx: &Ctx, signal: &ProviderUnlinked) -> Fallible {
    let ctx = ctx.with_id_scope(IdScope::Federated);
    let provider = signal.provider.as_str();
    let user = signal.user.as_str();
    match clear_pair(&ctx, &signal.user, provider) {
        Ok((unstarred, removed)) => log!(
            ctx,
            info,
            log_events::UNLINKED_CLEARED,
            user = user,
            provider = provider,
            unstarred = unstarred,
            playlists_removed = removed
        ),
        Err(failure) => log!(
            ctx,
            warn,
            log_events::UNLINKED_CLEAR_FAILED,
            user = user,
            provider = provider,
            code = failure.code().as_str()
        ),
    }
    Ok(())
}

fn on_user_removed(ctx: &Ctx, signal: &UserRemoved) -> Fallible {
    shared_db(ctx)?
        .get(ctx)?
        .write(|sql| store::forget_user(sql, signal.user.as_str()))
}

/// Register the `mirror_*` tables, `[mirror]` validation, the mirror job and
/// the unlink and user-removal cleanup.
///
/// # Errors
///
/// Returns a registration failure when a declaration conflicts with one
/// another module already made.
pub fn register(registry: &mut Registry) -> Fallible {
    let module = Arc::new(MirrorModule::default());
    registry.config_check(configure);
    registry.provide::<dyn MirrorState>(module)?;
    registry.migration("mirror", 1, include_str!("schema.sql"))?;
    registry.job(log_events::RUN, job)?;
    registry.on::<ProviderUnlinked>(on_unlinked);
    registry.on::<UserRemoved>(on_user_removed);
    Ok(())
}
