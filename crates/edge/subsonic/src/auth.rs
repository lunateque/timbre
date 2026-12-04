//! Subsonic credential extraction, legacy `enc:` password decoding, and
//! protocol denial rendering.

use crate::LEGACY_TOKEN_SCHEME;
use crate::error;
use crate::format::{respond_error, respond_error_status};
use timbre_kernel::credential::{Credential, CredentialKind};
use timbre_kernel::guard::{Denial, Extraction};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::{Ctx, Secret};

/// Maximum decoded byte length accepted for a Subsonic `p` parameter.
pub const MAX_PASSWORD_BYTES: usize = 4096;

/// Pull one unique query/form value for `key`. Repeated occurrences with
/// different values are marked conflicting so auth never silently picks one.
enum Unique<'a> {
    Absent,
    One(&'a str),
    Conflict,
}

fn unique_param<'a>(request: &'a Request, key: &'a str) -> Unique<'a> {
    let mut found: Option<&'a str> = None;
    for value in request.query_all(key) {
        match found {
            None => found = Some(value),
            Some(prev) if prev == value => {}
            Some(_) => return Unique::Conflict,
        }
    }
    found.map_or(Unique::Absent, Unique::One)
}

/// Extract an OpenSubsonic or legacy Subsonic credential from `request`.
///
/// Supported mutually-exclusive mechanisms:
/// - `apiKey` -> [`Credential::ApiKey`]
/// - `u` + `p` -> [`Credential::Password`]
/// - `u` + `t` + `s` -> [`Credential::Scheme`] (`subsonic.legacy_token`)
///
/// Combining mechanisms or repeating a credential key with conflicting values
/// yields [`Extraction::Conflict`] (Subsonic error 43). Incomplete parameters
/// yield [`Extraction::None`] (Subsonic error 10).
#[must_use]
pub fn extract_credential(request: &Request) -> Extraction {
    let api_key = unique_param(request, "apiKey");
    let user = unique_param(request, "u");
    let pass = unique_param(request, "p");
    let token = unique_param(request, "t");
    let salt = unique_param(request, "s");

    if matches!(api_key, Unique::Conflict)
        || matches!(user, Unique::Conflict)
        || matches!(pass, Unique::Conflict)
        || matches!(token, Unique::Conflict)
        || matches!(salt, Unique::Conflict)
    {
        return Extraction::Conflict;
    }

    let has_api = matches!(api_key, Unique::One(_));
    let has_user = matches!(user, Unique::One(_));
    let has_pass = matches!(pass, Unique::One(_));
    let has_token = matches!(token, Unique::One(_));
    let has_salt = matches!(salt, Unique::One(_));

    // Combining apiKey with any legacy credential parameter is a conflict (43).
    if has_api && (has_user || has_pass || has_token || has_salt) {
        return Extraction::Conflict;
    }
    // Combining plaintext/enc password with token/salt is a conflict (43).
    if has_pass && (has_token || has_salt) {
        return Extraction::Conflict;
    }

    if let Unique::One(raw_key) = api_key {
        if raw_key.is_empty() {
            return Extraction::None;
        }
        return Extraction::One(Credential::ApiKey(Secret::new(raw_key.to_owned())));
    }

    if let (Unique::One(u), Unique::One(p)) = (&user, &pass) {
        if u.is_empty() || p.is_empty() {
            return Extraction::None;
        }
        return Extraction::One(Credential::Password {
            user: (*u).to_owned(),
            secret: Secret::new((*p).to_owned()),
        });
    }

    if let (Unique::One(u), Unique::One(t), Unique::One(s)) = (&user, &token, &salt) {
        if u.is_empty() || t.is_empty() || s.is_empty() {
            return Extraction::None;
        }
        return Extraction::One(Credential::Scheme {
            name: LEGACY_TOKEN_SCHEME,
            user: (*u).to_owned(),
            fields: vec![
                ("t".to_owned(), Secret::new((*t).to_owned())),
                ("s".to_owned(), Secret::new((*s).to_owned())),
            ],
        });
    }

    Extraction::None
}

/// Decode a Subsonic `p` parameter: either raw UTF-8 or `enc:<hex>` UTF-8.
///
/// Rejects odd-length hex, non-hex characters, invalid UTF-8 and payloads
/// larger than [`MAX_PASSWORD_BYTES`].
#[must_use]
pub fn decode_enc_password(raw: &str) -> Option<String> {
    if let Some(hex) = raw.strip_prefix("enc:") {
        let bytes = hex.as_bytes();
        if bytes.is_empty()
            || !bytes.len().is_multiple_of(2)
            || bytes.len() / 2 > MAX_PASSWORD_BYTES
        {
            return None;
        }
        let mut decoded = Vec::with_capacity(bytes.len() / 2);
        for &[hi, lo] in bytes.as_chunks::<2>().0 {
            let byte = (hex_nibble(hi)? << 4) | hex_nibble(lo)?;
            decoded.push(byte);
        }
        String::from_utf8(decoded).ok()
    } else if raw.is_empty() || raw.len() > MAX_PASSWORD_BYTES {
        None
    } else {
        Some(raw.to_owned())
    }
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Render a kernel guard [`Denial`] into the exact OpenSubsonic error response.
#[must_use]
pub fn deny(ctx: &Ctx, request: &Request, denial: Denial) -> Response {
    match denial {
        Denial::Missing => respond_error(
            ctx,
            request,
            error::MISSING_PARAM,
            "Required parameter is missing.",
        ),
        Denial::Conflict => respond_error(
            ctx,
            request,
            error::CONFLICTING_AUTH,
            "Multiple conflicting authentication mechanisms provided.",
        ),
        Denial::Unsupported(CredentialKind::Scheme(_)) => respond_error(
            ctx,
            request,
            error::TOKEN_NOT_SUPPORTED,
            "Token authentication not supported.",
        ),
        Denial::Unsupported(_) => respond_error(
            ctx,
            request,
            error::AUTH_NOT_SUPPORTED,
            "Provided authentication mechanism not supported.",
        ),
        Denial::Rejected => {
            if request.query_first("apiKey").is_some() {
                respond_error(ctx, request, error::INVALID_API_KEY, "Invalid API key.")
            } else {
                respond_error(
                    ctx,
                    request,
                    error::WRONG_CREDENTIALS,
                    "Wrong username or password.",
                )
            }
        }
        Denial::Throttled => respond_error_status(
            ctx,
            request,
            429,
            error::GENERIC,
            "Too many authentication attempts.",
        )
        .with_header("retry-after", b"60"),
        Denial::Forbidden(_) => respond_error(
            ctx,
            request,
            error::FORBIDDEN,
            "User is not authorized for the given operation.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use timbre_kernel::http::{Body, Method};

    fn req(query: &[(&str, &str)]) -> Request {
        Request {
            method: Method::Get,
            path: "/rest/ping".to_owned(),
            param: None,
            params: Vec::new(),
            query: query
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            headers: Vec::new(),
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4533),
            client: IpAddr::V4(Ipv4Addr::LOCALHOST),
            from_trusted_proxy: false,
            body: Body::Empty,
        }
    }

    #[test]
    fn extracts_api_key_password_and_legacy_token_and_detects_conflicts() {
        assert!(matches!(
            extract_credential(&req(&[("apiKey", "abc_123")])),
            Extraction::One(Credential::ApiKey(_))
        ));
        assert!(matches!(
            extract_credential(&req(&[("u", "alice"), ("p", "secret")])),
            Extraction::One(Credential::Password { .. })
        ));
        assert!(matches!(
            extract_credential(&req(&[("u", "alice"), ("t", "deadbeef"), ("s", "salt")])),
            Extraction::One(Credential::Scheme { name, .. }) if name == LEGACY_TOKEN_SCHEME
        ));
        // Conflicting mechanisms -> Conflict (code 43).
        assert!(matches!(
            extract_credential(&req(&[("apiKey", "k"), ("u", "alice")])),
            Extraction::Conflict
        ));
        assert!(matches!(
            extract_credential(&req(&[
                ("u", "alice"),
                ("p", "pw"),
                ("t", "tok"),
                ("s", "salt")
            ])),
            Extraction::Conflict
        ));
        assert!(matches!(
            extract_credential(&req(&[("apiKey", "a"), ("apiKey", "b")])),
            Extraction::Conflict
        ));
        // Incomplete credentials -> None (code 10).
        assert!(matches!(
            extract_credential(&req(&[("u", "alice"), ("t", "tok")])),
            Extraction::None
        ));
        assert!(matches!(
            extract_credential(&req(&[("apiKey", "")])),
            Extraction::None
        ));
    }

    #[test]
    fn decodes_enc_hex_passwords_strictly() {
        assert_eq!(
            decode_enc_password("enc:736573616d65"),
            Some("sesame".to_owned())
        );
        assert_eq!(decode_enc_password("plain"), Some("plain".to_owned()));
        assert_eq!(decode_enc_password("enc:"), None);
        assert_eq!(decode_enc_password("enc:abc"), None);
        assert_eq!(decode_enc_password("enc:zz"), None);
        assert_eq!(decode_enc_password("enc:ffff"), None);
    }
}
