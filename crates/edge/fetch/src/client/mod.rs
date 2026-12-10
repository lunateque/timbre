//! Outbound HTTP/HTTPS client with redirect verification, cross-origin header
//! stripping, byte limits, timeouts and safe structured logging.

mod types;

pub use types::{FetchBytesResponse, FetchMethod, FetchRequest, FetchResponse};

use crate::body::{BodyTimeout, BoundedChunks, EmptyChunks, FetchAudit, collect_chunks};
use crate::failures::{FetchFailure, RESPONSE_TOO_LARGE, TOO_MANY_REDIRECTS};
use crate::guard::{DEFAULT_MAX_REDIRECTS, FetchPolicy, validate_and_pin, validate_for_proxy};
use crate::headers::validate_plugin_headers;
use crate::log_events::{FETCH_COMPLETED, FETCH_FAILED, FETCH_PROXY_TUNNEL, FETCH_REDIRECT};
use crate::transport::{ProxyConfig, SendParams, build_tls_connector, send_pinned, send_proxied};
use crate::url::ParsedUrl;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, LOCATION};
use std::pin::Pin;
use timbre_kernel::http::Chunks;
use timbre_kernel::{Ctx, Fallible, Secret, log};
use tokio::time::Instant;
use tokio_rustls::TlsConnector;

/// DNS-pinned, SSRF-guarded outbound HTTP/HTTPS fetcher.
#[derive(Clone)]
pub struct Fetcher {
    policy: FetchPolicy,
    proxy: Option<ProxyConfig>,
    tls: TlsConnector,
}

impl Fetcher {
    /// Construct a new [`Fetcher`] enforcing `policy` with `WebPKI` root
    /// certificates backed by `aws-lc-rs`.
    ///
    /// # Errors
    /// Returns `fetch.tls_failed` if the `rustls` client configuration cannot
    /// be initialized, or `fetch.proxy_failed` if `policy.proxy_url` is invalid.
    pub fn new(policy: FetchPolicy) -> Fallible<Self> {
        let proxy = match &policy.proxy_url {
            Some(secret_url) => Some(ProxyConfig::parse(secret_url.expose())?),
            None => None,
        };
        let tls = build_tls_connector()?;
        Ok(Self { policy, proxy, tls })
    }

    /// Active [`FetchPolicy`] enforced on every request and redirect hop.
    pub fn policy(&self) -> &FetchPolicy {
        &self.policy
    }

    /// Execute an outbound HTTP/HTTPS request and return a streaming response.
    ///
    /// Enforces `FetchPolicy::timeout` on DNS/connect/TLS/response headers per
    /// hop and `FetchPolicy::idle_timeout` between consecutive body chunks,
    /// without imposing a total transfer timeout or the buffered 16 MiB body
    /// cap (unless `FetchPolicy::max_stream_bytes` is explicitly configured).
    ///
    /// # Errors
    /// Returns `fetch.*` failures for invalid URLs, SSRF/host/port/scheme
    /// rejections, invalid plugin headers, redirect limits, transport or TLS
    /// errors, timeouts, and oversized declared responses.
    pub async fn fetch(&self, ctx: &Ctx, req: FetchRequest) -> Fallible<FetchResponse> {
        self.fetch_with_limits(
            ctx,
            req,
            self.policy.max_stream_bytes,
            BodyTimeout::Idle(self.policy.idle_timeout),
        )
        .await
    }

    /// Execute an outbound fetch and buffer the complete response body up to
    /// `FetchPolicy::max_bytes` within `FetchPolicy::timeout`.
    ///
    /// # Errors
    /// Returns any `fetch.*` error raised while fetching or reading the body.
    pub async fn fetch_bytes(&self, ctx: &Ctx, req: FetchRequest) -> Fallible<FetchBytesResponse> {
        let total_deadline = Instant::now() + self.policy.timeout;
        let response = self
            .fetch_with_limits(
                ctx,
                req,
                Some(self.policy.max_bytes),
                BodyTimeout::Total(total_deadline),
            )
            .await?;
        let bytes = collect_chunks(response.body).await?;
        Ok(FetchBytesResponse {
            status: response.status,
            final_url: response.final_url,
            headers: response.headers,
            content_type: response.content_type,
            bytes,
        })
    }

    async fn fetch_with_limits(
        &self,
        ctx: &Ctx,
        req: FetchRequest,
        max_bytes: Option<u64>,
        body_timeout: BodyTimeout,
    ) -> Fallible<FetchResponse> {
        let started = Instant::now();

        let mut active_headers = validate_plugin_headers(req.headers.expose())?;
        let mut current_url = ParsedUrl::parse(&req.url)?;
        let method = req.method;
        let max_hops = self.policy.max_redirects.min(DEFAULT_MAX_REDIRECTS);
        let mut hops: usize = 0;

        loop {
            let hop_deadline = match body_timeout {
                BodyTimeout::Total(deadline) => deadline,
                BodyTimeout::Idle(_) => Instant::now() + self.policy.timeout,
            };
            let host_label = current_url.host_str();
            let path_label = current_url.path().to_owned();
            let send_params = SendParams {
                tls: &self.tls,
                url: &current_url,
                method: method.to_http(),
                range: req.range,
                if_range: req.if_range.as_deref(),
                headers: &active_headers,
                deadline: hop_deadline,
            };

            let send_result = if let Some(proxy) = &self.proxy {
                validate_for_proxy(ctx, &current_url, &self.policy, proxy)?;
                let proxy_label = proxy.redacted_label();
                log!(
                    ctx,
                    debug,
                    FETCH_PROXY_TUNNEL,
                    proxy = proxy_label.as_str(),
                    host = host_label.as_str(),
                );
                send_proxied(proxy, send_params).await
            } else {
                let pinned_addrs =
                    validate_and_pin(ctx, &current_url, &self.policy, hop_deadline).await?;
                send_pinned(&pinned_addrs, send_params).await
            };

            let response = match send_result {
                Ok(resp) => resp,
                Err(err) => {
                    log_failed(ctx, &host_label, &path_label, err.code().as_str(), started);
                    return Err(err);
                }
            };

            let (parts, incoming) = response.into_parts();
            let status = parts.status.as_u16();

            if is_redirect_status(status)
                && let Some(location_val) = parts.headers.get(LOCATION)
            {
                let hop = RedirectHop {
                    current_url: &current_url,
                    location: location_val,
                    status,
                    hops,
                    max_hops,
                    started,
                };
                current_url = follow_redirect(ctx, hop, &mut active_headers)?;
                drop(incoming);
                hops += 1;
                continue;
            }

            return build_response(
                ctx,
                &current_url,
                method,
                &parts,
                incoming,
                ResponseLimits {
                    started,
                    max_bytes,
                    body_timeout,
                },
            );
        }
    }
}

#[derive(Clone, Copy)]
struct RedirectHop<'a> {
    current_url: &'a ParsedUrl,
    location: &'a http::HeaderValue,
    status: u16,
    hops: usize,
    max_hops: usize,
    started: Instant,
}

fn follow_redirect(
    ctx: &Ctx,
    hop: RedirectHop<'_>,
    active_headers: &mut Vec<(http::header::HeaderName, http::header::HeaderValue)>,
) -> Fallible<ParsedUrl> {
    let host_label = hop.current_url.host_str();
    let path_label = hop.current_url.path();
    if hop.hops >= hop.max_hops {
        log_failed(
            ctx,
            &host_label,
            path_label,
            TOO_MANY_REDIRECTS.as_str(),
            hop.started,
        );
        return Err(FetchFailure::TooManyRedirects {
            max_hops: hop.max_hops,
        }
        .boxed());
    }
    let location_str = hop.location.to_str().map_err(|_| {
        FetchFailure::InvalidUrl {
            reason: "redirect `Location` header is not valid ASCII".to_owned(),
        }
        .boxed()
    })?;
    let next_url = hop.current_url.resolve(location_str)?;
    let cross_origin = next_url.origin() != hop.current_url.origin();
    if cross_origin {
        active_headers.clear();
    }
    let next_host = next_url.host_str();
    log!(
        ctx,
        debug,
        FETCH_REDIRECT,
        from_host = host_label.as_str(),
        to_host = next_host.as_str(),
        status = hop.status,
        hop = hop.hops + 1,
        cross_origin = cross_origin,
    );
    Ok(next_url)
}

#[derive(Clone, Copy)]
struct ResponseLimits {
    started: Instant,
    max_bytes: Option<u64>,
    body_timeout: BodyTimeout,
}

fn build_response(
    ctx: &Ctx,
    current_url: &ParsedUrl,
    method: FetchMethod,
    parts: &http::response::Parts,
    incoming: hyper::body::Incoming,
    limits: ResponseLimits,
) -> Fallible<FetchResponse> {
    let ResponseLimits {
        started,
        max_bytes,
        body_timeout,
    } = limits;
    let status = parts.status.as_u16();
    let host_label = current_url.host_str();
    let path_label = current_url.path().to_owned();
    let content_length = parse_content_length(&parts.headers);
    let content_type = parts
        .headers
        .get(CONTENT_TYPE)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    let headers = collect_headers(&parts.headers);

    if method != FetchMethod::Head
        && let Some(limit) = max_bytes
        && let Some(declared) = content_length
        && declared > limit
    {
        log_failed(
            ctx,
            &host_label,
            &path_label,
            RESPONSE_TOO_LARGE.as_str(),
            started,
        );
        return Err(FetchFailure::ResponseTooLarge { max_bytes: limit }.boxed());
    }

    let body: Pin<Box<dyn Chunks + Send + Sync>> =
        if method == FetchMethod::Head || matches!(status, 204 | 304) {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            log!(
                ctx,
                info,
                FETCH_COMPLETED,
                host = host_label.as_str(),
                path = path_label.as_str(),
                status = status,
                bytes = 0_u64,
                elapsed_ms = elapsed_ms,
            );
            Box::pin(EmptyChunks)
        } else {
            Box::pin(BoundedChunks::new(
                incoming,
                body_timeout,
                max_bytes,
                FetchAudit {
                    ctx: ctx.clone(),
                    host: host_label,
                    path: path_label,
                    status,
                    started,
                },
            ))
        };

    Ok(FetchResponse {
        status,
        final_url: Secret::new(current_url.to_url_string()),
        headers,
        content_length,
        content_type,
        body,
    })
}

const fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn parse_content_length(headers: &http::HeaderMap) -> Option<u64> {
    let val = headers.get(CONTENT_LENGTH)?.to_str().ok()?.trim();
    if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    val.parse::<u64>().ok()
}

fn collect_headers(headers: &http::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect()
}

fn log_failed(ctx: &Ctx, host: &str, path: &str, code: &'static str, started: Instant) {
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    log!(
        ctx,
        warn,
        FETCH_FAILED,
        host = host,
        path = path,
        code = code,
        elapsed_ms = elapsed_ms,
    );
}
