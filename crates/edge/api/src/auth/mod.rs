//! Header-only credential extraction and JSON denial rendering for `/api/v1`.

use crate::envelope::json_error;
use crate::failures::{AUTH_CONFLICT, AUTH_UNSUPPORTED, FORBIDDEN, THROTTLED, UNAUTHORIZED};
use timbre_kernel::credential::Credential;
use timbre_kernel::guard::{Denial, Extraction};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::{Ctx, Secret};

const WWW_AUTHENTICATE_VALUE: &[u8] = b"ApiKey, Bearer";

/// Status of one independent header credential source.
enum Source {
    Absent,
    /// Header(s) present: `Some(cred)` if well-formed, `None` if empty,
    /// malformed, unknown scheme, or non-UTF-8.
    Present(Option<Credential>),
    /// Multiple headers or differing values within this source.
    Conflict,
}

fn single_header<'a>(request: &'a Request, name: &str) -> Result<Option<&'a [u8]>, ()> {
    let mut found: Option<&'a [u8]> = None;
    for (stored, value) in &request.headers {
        if stored.eq_ignore_ascii_case(name) {
            if found.is_some() {
                return Err(());
            }
            found = Some(value.as_slice());
        }
    }
    Ok(found)
}

fn is_valid_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic())
}

fn extract_api_key_header(request: &Request) -> Source {
    let Ok(header) = single_header(request, "x-timbre-key") else {
        return Source::Conflict;
    };
    let Some(first) = header else {
        return Source::Absent;
    };
    let parsed = std::str::from_utf8(first).ok().and_then(|text| {
        let trimmed = text.trim_matches([' ', '\t']);
        is_valid_token(trimmed).then(|| Credential::ApiKey(Secret::new(trimmed.to_owned())))
    });
    Source::Present(parsed)
}

fn extract_authorization_header(request: &Request) -> Source {
    let Ok(header) = single_header(request, "authorization") else {
        return Source::Conflict;
    };
    let Some(first) = header else {
        return Source::Absent;
    };
    Source::Present(parse_authorization(first))
}

fn parse_authorization(raw: &[u8]) -> Option<Credential> {
    let text = std::str::from_utf8(raw).ok()?;
    let trimmed = text.trim_matches([' ', '\t']);
    let (scheme, rest) = trimmed.split_once(' ')?;
    // Require a single space separator and a printable ASCII token (`0x21..=0x7E`).
    if !is_valid_token(rest) {
        return None;
    }
    if scheme.eq_ignore_ascii_case("apikey") {
        Some(Credential::ApiKey(Secret::new(rest.to_owned())))
    } else if scheme.eq_ignore_ascii_case("bearer") {
        Some(Credential::Bearer(Secret::new(rest.to_owned())))
    } else {
        None
    }
}

fn parse_forwarded_user(raw: &[u8]) -> Option<&str> {
    std::str::from_utf8(raw)
        .ok()
        .map(|s| s.trim_matches([' ', '\t']))
}

fn extract_forwarded_headers(request: &Request) -> Source {
    if !request.from_trusted_proxy {
        return Source::Absent;
    }
    let Ok(remote) = single_header(request, "remote-user") else {
        return Source::Conflict;
    };
    let Ok(forwarded) = single_header(request, "x-forwarded-user") else {
        return Source::Conflict;
    };
    let chosen = match (remote, forwarded) {
        (None, None) => return Source::Absent,
        (Some(raw), None) | (None, Some(raw)) => parse_forwarded_user(raw),
        (Some(r), Some(f)) => match (parse_forwarded_user(r), parse_forwarded_user(f)) {
            (Some(a), Some(b)) if a == b => Some(a),
            _ => return Source::Conflict,
        },
    };
    let parsed = chosen
        .filter(|user| !user.is_empty())
        .map(|user| Credential::Forwarded {
            user: user.to_owned(),
        });
    Source::Present(parsed)
}

/// Extract a header-only `/api/v1` credential from `request`.
///
/// Supported mutually-exclusive sources:
/// - `X-Timbre-Key: <key>` -> [`Credential::ApiKey`]
/// - `Authorization: ApiKey <key>` -> [`Credential::ApiKey`]
/// - `Authorization: Bearer <token>` -> [`Credential::Bearer`]
/// - `Remote-User` / `X-Forwarded-User` (ONLY when `request.from_trusted_proxy`
///   is `true`) -> [`Credential::Forwarded`]
///
/// Supplying more than one source, duplicate `Authorization`/`X-Timbre-Key`
/// lines, or conflicting forwarded user headers yields [`Extraction::Conflict`].
/// Malformed, empty, unknown-scheme, or non-UTF-8 headers alone yield
/// [`Extraction::None`].
#[must_use]
pub fn extract_credential(request: &Request) -> Extraction {
    let sources = [
        extract_api_key_header(request),
        extract_authorization_header(request),
        extract_forwarded_headers(request),
    ];

    let mut present_count = 0usize;
    let mut credential: Option<Credential> = None;

    for source in sources {
        match source {
            Source::Absent => {}
            Source::Conflict => return Extraction::Conflict,
            Source::Present(cred) => {
                present_count += 1;
                if credential.is_none() {
                    credential = cred;
                }
            }
        }
    }

    if present_count > 1 {
        return Extraction::Conflict;
    }
    match credential {
        Some(cred) => Extraction::One(cred),
        None => Extraction::None,
    }
}

/// Render a kernel guard [`Denial`] into the `/api/v1` JSON error envelope.
#[must_use]
pub fn deny(_ctx: &Ctx, _request: &Request, denial: Denial) -> Response {
    match denial {
        Denial::Missing => json_error(401, UNAUTHORIZED, "Authentication is required.")
            .with_header("www-authenticate", WWW_AUTHENTICATE_VALUE),
        Denial::Conflict => json_error(
            401,
            AUTH_CONFLICT,
            "Multiple conflicting authentication credentials were provided.",
        )
        .with_header("www-authenticate", WWW_AUTHENTICATE_VALUE),
        Denial::Rejected => json_error(401, UNAUTHORIZED, "Authentication failed.")
            .with_header("www-authenticate", WWW_AUTHENTICATE_VALUE),
        Denial::Unsupported(_) => json_error(
            401,
            AUTH_UNSUPPORTED,
            "The provided authentication mechanism is not supported.",
        )
        .with_header("www-authenticate", WWW_AUTHENTICATE_VALUE),
        Denial::Throttled => json_error(429, THROTTLED, "Too many authentication attempts.")
            .with_header("retry-after", b"60"),
        Denial::Forbidden(_) => json_error(
            403,
            FORBIDDEN,
            "You do not have permission to perform this action.",
        ),
    }
}

#[cfg(test)]
mod tests;
