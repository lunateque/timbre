//! The `Radio` port: station storage plus the shared live streams.

use crate::config::{Settings, shared_db};
use crate::failures::RadioFailure;
use crate::hub::Hub;
use crate::live::{Listener, Live};
use crate::playlist::is_stream_url;
use crate::{MANAGE, log_events, store, upstream};
use std::future::poll_fn;
use std::sync::Arc;
use std::time::SystemTime;
use timbre_edge_crypto::{base32, random_bytes};
use timbre_edge_fetch::Fetcher;
use timbre_kernel::page::{Page, PageRequest, Window};
use timbre_kernel::radio::{NewStation, NowPlaying, Radio, RadioStream, Station, StationUpdate};
use timbre_kernel::{BoxFuture, Ctx, Fallible, log};

const ID_BYTES: usize = 16;
const MAX_NAME_CHARS: usize = 200;
const MAX_URL_BYTES: usize = 2048;

#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) settings: Settings,
    pub(crate) hub: Arc<Hub>,
}

fn require_manager(ctx: &Ctx) -> Fallible<String> {
    match ctx.principal() {
        Some(principal) if principal.has(MANAGE) => Ok(principal.user().as_str().to_owned()),
        _ => {
            ctx.deny_permission(MANAGE);
            Err(RadioFailure::Forbidden.boxed())
        }
    }
}

fn clean_name(raw: &str) -> Fallible<String> {
    let name = raw.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(RadioFailure::InvalidInput(
            "A station name must be 1 to 200 characters without control characters.",
        )
        .boxed());
    }
    Ok(name.to_owned())
}

fn clean_url(raw: &str, message: &'static str) -> Fallible<String> {
    let url = raw.trim();
    if url.len() > MAX_URL_BYTES || !is_stream_url(url) {
        return Err(RadioFailure::InvalidInput(message).boxed());
    }
    Ok(url.to_owned())
}

const STREAM_URL_MESSAGE: &str = "The stream URL must be an absolute http or https URL.";
const HOMEPAGE_MESSAGE: &str = "The homepage URL must be an absolute http or https URL.";

fn clean_homepage(raw: Option<&str>) -> Fallible<Option<String>> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(url) => clean_url(url, HOMEPAGE_MESSAGE).map(Some),
    }
}

fn new_id() -> Fallible<String> {
    let bytes: [u8; ID_BYTES] = random_bytes()?;
    Ok(base32::encode(&bytes))
}

impl Service {
    fn station(ctx: &Ctx, id: &str) -> Fallible<Station> {
        shared_db(ctx)?
            .get(ctx)?
            .read(|sql| store::by_id(sql, id))?
            .ok_or_else(|| RadioFailure::NotFound.boxed())
    }

    fn start_upstream(&self, ctx: &Ctx, live: &Arc<Live>) -> Fallible {
        let fetcher = Fetcher::new(self.settings.fetch_policy(ctx))?;
        let task_ctx = Ctx::root(ctx.kernel());
        ctx.spawn(Box::pin(upstream::run(
            task_ctx,
            Arc::clone(&self.hub),
            Arc::clone(live),
            fetcher,
        )));
        Ok(())
    }

    async fn attach(&self, ctx: Ctx, station: Station) -> Fallible<RadioStream> {
        let joined = self
            .hub
            .join(&ctx, &station.id, &station.stream_url)
            .map_err(RadioFailure::boxed)?;
        let mut listener: Listener = joined.listener;
        if joined.start
            && let Err(err) = self.start_upstream(&ctx, listener.live())
        {
            listener.live().request_stop();
            self.hub.retire(listener.live());
            listener.mark_failed();
            return Err(err);
        }
        let live = Arc::clone(listener.live());
        let content_type = match poll_fn(|cx| live.poll_ready(cx)).await {
            Ok(content_type) => content_type,
            Err(err) => {
                listener.mark_failed();
                return Err(err);
            }
        };
        let user = ctx
            .principal()
            .map_or_else(String::new, |p| p.user().as_str().to_owned());
        log!(
            ctx,
            info,
            log_events::LISTENER_JOINED,
            station = station.id.as_str(),
            user = user.as_str(),
            listeners = live.listener_count()
        );
        Ok(RadioStream {
            content_type,
            body: Box::pin(listener),
        })
    }
}

impl timbre_kernel::Port for Service {}

impl Radio for Service {
    fn list(&self, ctx: &Ctx, page: PageRequest<'_>) -> Fallible<Page<Station>> {
        let win = Window::new(page)?;
        let rows = shared_db(ctx)?
            .get(ctx)?
            .read(|sql| store::list(sql, win))?;
        Ok(win.page(rows))
    }

    fn get(&self, ctx: &Ctx, id: &str) -> Fallible<Station> {
        Self::station(ctx, id)
    }

    fn create(&self, ctx: &Ctx, input: &NewStation<'_>) -> Fallible<Station> {
        let user = require_manager(ctx)?;
        let now = SystemTime::now();
        let station = Station {
            id: new_id()?,
            name: clean_name(input.name)?,
            stream_url: clean_url(input.stream_url, STREAM_URL_MESSAGE)?,
            homepage_url: clean_homepage(input.homepage_url)?,
            created_by: user.clone(),
            created_at: now,
            updated_at: now,
        };
        let max = self.settings.max_stations;
        shared_db(ctx)?.get(ctx)?.write(|sql| {
            if store::count(sql)? >= max {
                return Err(RadioFailure::LimitReached.boxed());
            }
            store::insert(sql, &station)
        })?;
        log!(
            ctx,
            info,
            log_events::STATION_CREATED,
            station = station.id.as_str(),
            user = user.as_str()
        );
        Ok(station)
    }

    fn update(&self, ctx: &Ctx, id: &str, update: &StationUpdate<'_>) -> Fallible<Station> {
        let user = require_manager(ctx)?;
        let name = update.name.map(clean_name).transpose()?;
        let stream_url = update
            .stream_url
            .map(|url| clean_url(url, STREAM_URL_MESSAGE))
            .transpose()?;
        let homepage = update.homepage_url.map(clean_homepage).transpose()?;
        let (station, url_changed) = shared_db(ctx)?.get(ctx)?.write(|sql| {
            let mut station =
                store::by_id(sql, id)?.ok_or_else(|| RadioFailure::NotFound.boxed())?;
            let url_changed = stream_url
                .as_ref()
                .is_some_and(|url| *url != station.stream_url);
            if let Some(name) = name {
                station.name = name;
            }
            if let Some(url) = stream_url {
                station.stream_url = url;
            }
            if let Some(homepage) = homepage {
                station.homepage_url = homepage;
            }
            station.updated_at = SystemTime::now().max(station.created_at);
            store::update(sql, &station)?;
            Ok((station, url_changed))
        })?;
        if url_changed {
            self.hub.evict(&station.id);
        }
        log!(
            ctx,
            info,
            log_events::STATION_UPDATED,
            station = station.id.as_str(),
            user = user.as_str(),
            url_changed = url_changed
        );
        Ok(station)
    }

    fn delete(&self, ctx: &Ctx, id: &str) -> Fallible {
        let user = require_manager(ctx)?;
        let deleted = shared_db(ctx)?
            .get(ctx)?
            .write(|sql| store::delete(sql, id))?;
        if !deleted {
            return Err(RadioFailure::NotFound.boxed());
        }
        self.hub.evict(id);
        log!(
            ctx,
            info,
            log_events::STATION_DELETED,
            station = id,
            user = user.as_str()
        );
        Ok(())
    }

    fn listen(&self, ctx: &Ctx, id: &str) -> BoxFuture<Fallible<RadioStream>> {
        let ctx = ctx.clone();
        let id = id.to_owned();
        let service = self.clone();
        Box::pin(async move {
            let lookup_ctx = ctx.clone();
            let station = ctx
                .blocking(move || Self::station(&lookup_ctx, &id))
                .await??;
            service.attach(ctx, station).await
        })
    }

    fn now_playing(&self, ctx: &Ctx, id: &str) -> Fallible<NowPlaying> {
        let station = Self::station(ctx, id)?;
        let live = self.hub.live(&station.id);
        Ok(NowPlaying {
            station: station.id,
            title: live.as_ref().and_then(|live| live.title()),
            live: live.as_ref().is_some_and(|live| live.is_streaming()),
            listeners: live.map_or(0, |live| {
                u32::try_from(live.listener_count()).unwrap_or(u32::MAX)
            }),
        })
    }
}
