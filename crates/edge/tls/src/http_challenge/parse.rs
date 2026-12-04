//! Pure RFC 9112 / RFC 8555 HTTP-01 request-line parser and sanitizers.

/// Well-known ACME HTTP-01 path prefix.
pub(crate) const CHALLENGE_PREFIX: &str = "/.well-known/acme-challenge/";

/// Outcome of parsing a raw HTTP-01 request buffer.
#[cfg_attr(
    not(feature = "fuzzing"),
    expect(unreachable_pub, reason = "re-exported by the fuzzing feature")
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParsedChallengeRequest<'a> {
    /// Well-formed `GET` or `HEAD` request targeting an ACME challenge token.
    Challenge {
        /// `true` when the request method is `HEAD`.
        head: bool,
        /// Validated RFC 8555 token (`[A-Za-z0-9_-]{1,128}`).
        token: &'a str,
    },
    /// Well-formed `GET` or `HEAD` request targeting a safe HTTPS redirect path.
    Redirect(&'a str),
    /// Well-formed `GET` or `HEAD` with an invalid token or unsafe target path.
    NotFound,
    /// Malformed request line, bare LF/CR, or non-ASCII request line.
    BadRequest,
    /// Unsupported HTTP method (only `GET` and `HEAD` are served).
    MethodNotAllowed,
    /// Unsupported HTTP version (only `HTTP/1.1` and `HTTP/1.0` are served).
    VersionNotSupported,
}

/// Parse the request line from an HTTP-01 buffer (stopping at the first
/// `\r\n\r\n` header terminator and requiring strict `\r\n` line endings).
#[must_use]
pub(crate) fn parse_http_challenge_request(raw: &[u8]) -> ParsedChallengeRequest<'_> {
    let head = find_subslice(raw, b"\r\n\r\n").map_or(raw, |end| raw.get(..end).unwrap_or(raw));
    let line_bytes =
        find_subslice(head, b"\r\n").map_or(head, |end| head.get(..end).unwrap_or(head));
    if line_bytes.is_empty()
        || line_bytes
            .iter()
            .any(|&b| !b.is_ascii() || b == b'\r' || b == b'\n')
    {
        return ParsedChallengeRequest::BadRequest;
    }
    let Ok(request_line) = std::str::from_utf8(line_bytes) else {
        return ParsedChallengeRequest::BadRequest;
    };
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return ParsedChallengeRequest::BadRequest;
    };
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return ParsedChallengeRequest::VersionNotSupported;
    }
    let head_method = match method {
        "GET" => false,
        "HEAD" => true,
        _ => return ParsedChallengeRequest::MethodNotAllowed,
    };
    if let Some(token) = target.strip_prefix(CHALLENGE_PREFIX) {
        return if is_valid_acme_token(token) {
            ParsedChallengeRequest::Challenge {
                head: head_method,
                token,
            }
        } else {
            ParsedChallengeRequest::NotFound
        };
    }
    if is_safe_redirect_target(target) {
        ParsedChallengeRequest::Redirect(target)
    } else {
        ParsedChallengeRequest::NotFound
    }
}

/// RFC 8555 section 8.3 base64url challenge token syntax (`[A-Za-z0-9_-]{1,128}`).
#[must_use]
pub(crate) fn is_valid_acme_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 128
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Only allow printable US-ASCII origin-form paths starting with a single `/`
/// (never `//host`, `/\`, `\` or non-ASCII bytes that violate RFC 9110 headers).
#[must_use]
pub(crate) fn is_safe_redirect_target(target: &str) -> bool {
    target.starts_with('/')
        && !target.starts_with("//")
        && target.len() <= 2048
        && target.bytes().all(|b| b.is_ascii_graphic() && b != b'\\')
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
