//! Request and response types for [`super::Fetcher`].

use crate::url::ParsedUrl;
use std::fmt;
use std::pin::Pin;
use timbre_kernel::Secret;
use timbre_kernel::http::Chunks;
use timbre_kernel::media::ByteSpan;

/// Outbound HTTP methods supported by [`super::Fetcher`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FetchMethod {
    /// HTTP `GET`.
    Get,
    /// HTTP `HEAD`.
    Head,
}

impl FetchMethod {
    pub(super) fn to_http(self) -> http::Method {
        match self {
            Self::Get => http::Method::GET,
            Self::Head => http::Method::HEAD,
        }
    }
}

/// Outbound HTTP/HTTPS fetch request parameters.
#[derive(Clone)]
pub struct FetchRequest {
    /// Target URL (`https://...`, or `http://...` when `FetchPolicy::allow_http` is set).
    pub url: String,
    /// HTTP method (`GET` or `HEAD`).
    pub method: FetchMethod,
    /// Optional inclusive byte range sent via `Range: bytes=<start>-<end>`.
    pub range: Option<ByteSpan>,
    /// Optional `If-Range` validator (for example a strong `ETag`) sent on
    /// range requests to detect mid-stream object changes.
    pub if_range: Option<String>,
    /// Plugin-supplied request headers, kept inside [`Secret`] so auth tokens
    /// and cookies never reach logs or `Debug` dumps.
    pub headers: Secret<Vec<(String, String)>>,
}

impl fmt::Debug for FetchRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let safe_url = ParsedUrl::parse(&self.url)
            .map_or_else(|_| "<invalid-url>".to_owned(), |u| u.redacted_url());
        f.debug_struct("FetchRequest")
            .field("url", &safe_url)
            .field("method", &self.method)
            .field("range", &self.range)
            .field("has_if_range", &self.if_range.is_some())
            .field("headers", &self.headers)
            .finish()
    }
}

impl FetchRequest {
    /// Build a `GET` request with no range and no plugin headers.
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            method: FetchMethod::Get,
            range: None,
            if_range: None,
            headers: Secret::new(Vec::new()),
        }
    }

    /// Build a `HEAD` request with no range and no plugin headers.
    pub fn head(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            method: FetchMethod::Head,
            range: None,
            if_range: None,
            headers: Secret::new(Vec::new()),
        }
    }

    /// Attach an inclusive byte range (`Range: bytes=<start>-<end>`).
    #[must_use]
    pub fn with_range(mut self, span: ByteSpan) -> Self {
        self.range = Some(span);
        self
    }

    /// Attach an `If-Range` validator (for example a strong `ETag`).
    #[must_use]
    pub fn with_if_range(mut self, value: impl Into<String>) -> Self {
        self.if_range = Some(value.into());
        self
    }

    /// Replace all plugin-supplied headers.
    #[must_use]
    pub fn with_headers(mut self, headers: Secret<Vec<(String, String)>>) -> Self {
        self.headers = headers;
        self
    }

    /// Append one plugin-supplied header pair inside [`Secret`].
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let mut list = self.headers.into_inner();
        list.push((name.into(), value.into()));
        self.headers = Secret::new(list);
        self
    }
}

/// Streaming response returned by [`super::Fetcher::fetch`].
pub struct FetchResponse {
    /// Final HTTP status code after following redirects.
    pub status: u16,
    /// Final resolved URL after redirects, hidden inside [`Secret`].
    pub final_url: Secret<String>,
    /// Response headers as lowercased `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Declared `Content-Length`, if present and valid.
    pub content_length: Option<u64>,
    /// Declared `Content-Type`, if present.
    pub content_type: Option<String>,
    /// Streaming response body enforcing `max_bytes` and `timeout`.
    pub body: Pin<Box<dyn Chunks + Send + Sync>>,
}

impl FetchResponse {
    /// Lookup the first response header matching `name`, ASCII case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Buffered response returned by [`super::Fetcher::fetch_bytes`].
pub struct FetchBytesResponse {
    /// Final HTTP status code after following redirects.
    pub status: u16,
    /// Final resolved URL after redirects, hidden inside [`Secret`].
    pub final_url: Secret<String>,
    /// Response headers as lowercased `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Declared `Content-Type`, if present.
    pub content_type: Option<String>,
    /// Complete buffered response body bytes.
    pub bytes: Vec<u8>,
}

impl FetchBytesResponse {
    /// Lookup the first response header matching `name`, ASCII case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}
