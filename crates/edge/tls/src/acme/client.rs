//! Hardened outbound HTTPS client for ACME directory/order calls: pins
//! requests to the configured HTTPS directory host and port, bounds both
//! headers and body collection under `ACME_HTTP_TIMEOUT`, and caps bodies.

use super::acme_err;
use crate::config::https_directory_authority;
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use instant_acme::{BodyWrapper, BytesResponse, HttpClient};
use rustls::crypto::CryptoProvider;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use timbre_kernel::Fallible;

/// Hard cap on each outbound ACME HTTP response body (256 KiB).
const MAX_ACME_RESPONSE_BYTES: usize = 256 * 1024;
/// End-to-end per-request timeout covering both response headers and body read.
const ACME_HTTP_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct AcmeHttpClient {
    inner: Client<hyper_rustls::HttpsConnector<HttpConnector>, BodyWrapper<Bytes>>,
    allowed_host: String,
    allowed_port: u16,
}

impl AcmeHttpClient {
    pub(super) fn new(provider: Arc<CryptoProvider>, directory_url: &str) -> Fallible<Self> {
        let (host, allowed_port) = https_directory_authority(directory_url)
            .ok_or_else(|| acme_err("ACME directory URL has no valid HTTPS host/port"))?;
        let allowed_host = host.to_ascii_lowercase();
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| acme_err(&format!("failed to build ACME TLS client config: {err}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls_cfg)
            .https_only()
            .enable_http1()
            .build();
        let inner = Client::builder(TokioExecutor::new()).build(connector);
        Ok(Self {
            inner,
            allowed_host,
            allowed_port,
        })
    }

    fn allows_uri(&self, uri: &http::Uri) -> bool {
        allows_authority(uri, &self.allowed_host, self.allowed_port)
    }
}

fn allows_authority(uri: &http::Uri, allowed_host: &str, allowed_port: u16) -> bool {
    if uri.scheme_str() != Some("https") {
        return false;
    }
    let Some(raw_host) = uri.host() else {
        return false;
    };
    // `http::Uri::host()` keeps brackets on IPv6 literals (`"[::1]"`), whereas
    // `https_directory_authority` normalizes to bare `"::1"`.
    let norm_host = raw_host.trim_start_matches('[').trim_end_matches(']');
    let port = uri.port_u16().unwrap_or(443);
    norm_host.eq_ignore_ascii_case(allowed_host) && port == allowed_port
}

impl HttpClient for AcmeHttpClient {
    fn request(
        &self,
        req: http::Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        if !self.allows_uri(req.uri()) {
            return Box::pin(async {
                Err(instant_acme::Error::Str(
                    "refused ACME request to unexpected scheme, host or port",
                ))
            });
        }
        let fut = self.inner.request(req);
        Box::pin(async move {
            tokio::time::timeout(ACME_HTTP_TIMEOUT, async {
                let response = fut
                    .await
                    .map_err(|err| instant_acme::Error::Other(Box::new(err)))?;
                let (parts, body) = response.into_parts();
                let collected = Limited::new(body, MAX_ACME_RESPONSE_BYTES)
                    .collect()
                    .await
                    .map_err(instant_acme::Error::Other)?;
                let full = http::Response::from_parts(parts, Full::new(collected.to_bytes()));
                Ok(BytesResponse::from(full))
            })
            .await
            .map_err(|_| instant_acme::Error::Str("ACME HTTP request timed out"))?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_https_host_and_port_across_dns_ipv4_and_bracketed_ipv6() {
        let (v6_host, v6_port) =
            https_directory_authority("https://[::1]:14000/dir").expect("ipv6 authority");
        assert_eq!((v6_host, v6_port), ("::1", 14000));
        assert!(allows_authority(
            &"https://[::1]:14000/new-order".parse().expect("uri"),
            v6_host,
            v6_port
        ));
        assert!(!allows_authority(
            &"https://[::1]:443/new-order".parse().expect("uri"),
            v6_host,
            v6_port
        ));
        assert!(!allows_authority(
            &"http://[::1]:14000/new-order".parse().expect("uri"),
            v6_host,
            v6_port
        ));

        let (dns_host, dns_port) =
            https_directory_authority("https://acme-v02.api.letsencrypt.org/directory")
                .expect("dns authority");
        assert_eq!((dns_host, dns_port), ("acme-v02.api.letsencrypt.org", 443));
        assert!(allows_authority(
            &"https://ACME-V02.API.LETSENCRYPT.ORG/acme/new-acct"
                .parse()
                .expect("uri"),
            dns_host,
            dns_port
        ));
        assert!(!allows_authority(
            &"https://acme-v02.api.letsencrypt.org:8443/acme/new-acct"
                .parse()
                .expect("uri"),
            dns_host,
            dns_port
        ));
        assert!(!allows_authority(
            &"https://127.0.0.1/internal".parse().expect("uri"),
            dns_host,
            dns_port
        ));
    }
}
