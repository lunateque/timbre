//! Provider setup endpoints: `GET`/`PUT /api/v1/providers/{provider}/config`,
//! `DELETE /api/v1/providers/{provider}/config/{key}` and
//! `POST /api/v1/providers/{provider}/enabled`.

use crate::support::{ApiError, path_param};
use std::sync::Arc;
use timbre_edge_api::envelope::{from_failure_retry, json_ok, parse_json_body};
use timbre_edge_api::model_provider_setup::{
    ConfigPutRequest, EnabledRequest, device_poll_secs, provider_config_wire, provider_setup_wire,
};
use timbre_edge_api::model_providers::ProviderStatusWire;
use timbre_kernel::entity::ProviderId;
use timbre_kernel::http::{Request, Response};
use timbre_kernel::providers::{ConfigChange, ProviderSetup, ProviderSetupStatus};
use timbre_kernel::{BoxFuture, Ctx, Failure, Fallible};

/// Default device flow poll interval when the plugin declares none.
const DEFAULT_POLL_SECS: u64 = 5;
/// RFC 8628 asks a client told to slow down to add five seconds.
const SLOW_DOWN_EXTRA_SECS: u64 = 5;

fn require_setup(ctx: &Ctx) -> Result<Arc<dyn ProviderSetup>, ApiError> {
    ctx.ports()
        .get::<dyn ProviderSetup>()
        .ok_or_else(|| ApiError::unavailable("Provider setup is not available."))
}

fn provider_param(req: &Request) -> Result<ProviderId, ApiError> {
    let raw = path_param(req, "provider")?;
    ProviderId::parse(raw).map_err(|_| ApiError::invalid_param("Invalid provider identifier."))
}

/// Add each provider's setup fields to its `GET /api/v1/providers` entry.
pub(crate) async fn merge_setup(ctx: &Ctx, entries: &mut [ProviderStatusWire]) {
    let Ok(setup) = require_setup(ctx) else {
        return;
    };
    let Ok(all) = setup.setup_all(ctx).await else {
        return;
    };
    for status in all {
        if let Some(entry) = entries
            .iter_mut()
            .find(|e| e.id == status.provider.as_str())
        {
            entry.setup = Some(provider_setup_wire(status));
        }
    }
}

/// `409` with `retry_after_secs` for a device flow that is still waiting;
/// `None` for any other failure.
pub(crate) async fn pending_link_response(
    ctx: &Ctx,
    provider: &ProviderId,
    err: &dyn Failure,
) -> Option<Response> {
    let code = err.code();
    let slow_down = code.as_str() == "plugin.auth_slow_down";
    if code.as_str() != "plugin.auth_pending" && !slow_down {
        return None;
    }
    let mut poll = DEFAULT_POLL_SECS;
    if let Ok(setup) = require_setup(ctx)
        && let Ok(all) = setup.setup_all(ctx).await
        && let Some(secs) = all
            .iter()
            .find(|s| &s.provider == provider)
            .and_then(|s| device_poll_secs(&s.auth_hints))
    {
        poll = secs;
    }
    if slow_down {
        poll = poll.saturating_add(SLOW_DOWN_EXTRA_SECS);
    }
    Some(from_failure_retry(err, poll))
}

fn answer(ctx: &Ctx, result: Fallible<ProviderSetupStatus>) -> Response {
    match result {
        Ok(status) => json_ok(&provider_config_wire(status)),
        Err(err) => ApiError::Domain(err).into_response(ctx),
    }
}

/// `GET /api/v1/providers/{provider}/config`.
pub(crate) fn get_config(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let (provider, setup) =
            match provider_param(&req).and_then(|p| Ok((p, require_setup(&ctx)?))) {
                Ok(pair) => pair,
                Err(err) => return Ok(err.into_response(&ctx)),
            };
        let result = setup.setup(&ctx, &provider).await;
        Ok(answer(&ctx, result))
    })
}

/// `PUT /api/v1/providers/{provider}/config` with
/// `{"values": {"TIMBRE_KEY": "value" | null}}`.
pub(crate) fn put_config(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let (provider, setup) =
            match provider_param(&req).and_then(|p| Ok((p, require_setup(&ctx)?))) {
                Ok(pair) => pair,
                Err(err) => return Ok(err.into_response(&ctx)),
            };
        let body: ConfigPutRequest = match parse_json_body(&req) {
            Ok(body) => body,
            Err(err) => return Ok(ApiError::from(err).into_response(&ctx)),
        };
        let result = setup.configure(&ctx, &provider, body.into_changes()).await;
        Ok(answer(&ctx, result))
    })
}

/// `DELETE /api/v1/providers/{provider}/config/{key}`.
pub(crate) fn delete_config_key(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let (provider, setup) =
            match provider_param(&req).and_then(|p| Ok((p, require_setup(&ctx)?))) {
                Ok(pair) => pair,
                Err(err) => return Ok(err.into_response(&ctx)),
            };
        let key = match path_param(&req, "key") {
            Ok(key) => key.to_owned(),
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let change = ConfigChange { key, value: None };
        let result = setup.configure(&ctx, &provider, vec![change]).await;
        Ok(answer(&ctx, result))
    })
}

/// `POST /api/v1/providers/{provider}/enabled` with `{"enabled": bool}`.
pub(crate) fn set_enabled(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let (provider, setup) =
            match provider_param(&req).and_then(|p| Ok((p, require_setup(&ctx)?))) {
                Ok(pair) => pair,
                Err(err) => return Ok(err.into_response(&ctx)),
            };
        let body: EnabledRequest = match parse_json_body(&req) {
            Ok(body) => body,
            Err(err) => return Ok(ApiError::from(err).into_response(&ctx)),
        };
        let result = setup.set_enabled(&ctx, &provider, body.enabled).await;
        Ok(answer(&ctx, result))
    })
}
