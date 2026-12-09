//! Legacy Subsonic credential verification (`Password` and `subsonic.legacy_token`).
//!
//! Both providers decrypt encrypted device-secret copies stored in
//! `subsonic_legacy_secrets`, compare presented secrets in constant time, and
//! verify live user permissions and device expiry against `Directory`. Unknown
//! users and malformed inputs still perform an AEAD open and digest compare so
//! probes cannot distinguish missing accounts from wrong secrets.

use crate::config::shared_db;
use crate::keyfile::{DUMMY_AAD, DUMMY_PLAINTEXT, LoadedKey};
use crate::signals::secret_aad;
use crate::{LegacyModule, log_events, store};
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;
use timbre_edge_crypto::{Digest, Md5Digest, md5_pair, open, sha256};
use timbre_edge_subsonic::LEGACY_TOKEN_SCHEME;
use timbre_edge_subsonic::auth::decode_enc_password;
use timbre_kernel::credential::{
    Credential, CredentialProvider, RejectDetail, RejectReason, Verdict,
};
use timbre_kernel::directory::{Directory, DirectoryDevice};
use timbre_kernel::identity::{Identity, UserName};
use timbre_kernel::{BoxFuture, Ctx, Cursor, Fallible, MAX_PAGE_LIMIT, PageRequest, Secret, log};

/// Maximum number of stored encrypted device rows checked for one user.
pub(crate) const MAX_USER_DEVICES: usize = 64;
/// Minimum crypto iterations (AEAD open + digest compare) performed per
/// verification so unknown accounts and typical multi-device accounts perform
/// identical work.
const MIN_CRYPTO_WORK: usize = 4;
/// Maximum byte length accepted for the Subsonic `s` salt parameter.
const MAX_SALT_BYTES: usize = 256;
/// Safety bound on `Directory::devices` pagination walks.
pub(crate) const MAX_DEVICE_PAGES: usize = 64;

/// Dummy SHA-256 digest used when malformed password input runs dummy crypto work.
const DUMMY_SHA256: Digest = Digest::from_bytes([0x5a; 32]);
/// Dummy MD5 digest used when malformed token input runs dummy crypto work.
const DUMMY_MD5: Md5Digest = Md5Digest::from_bytes([0x5a; 16]);

/// Crypto operation counters for verifying constant-work guarantees in tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Work {
    opens: AtomicU64,
    comparisons: AtomicU64,
}

#[cfg(test)]
impl Work {
    fn open(&self) {
        self.opens.fetch_add(1, Ordering::Relaxed);
    }

    fn comparison(&self) {
        self.comparisons.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn counts(&self) -> (u64, u64) {
        (
            self.opens.load(Ordering::Relaxed),
            self.comparisons.load(Ordering::Relaxed),
        )
    }
}

enum Presented {
    Password(Digest),
    Token { salt: String, digest: Md5Digest },
}

enum ParsedCredential {
    Valid {
        user: UserName,
        presented: Presented,
    },
    MalformedPassword,
    MalformedToken,
}

enum Outcome {
    Accepted(Identity),
    Malformed,
    Unknown,
    Mismatch,
    Expired,
    DirectoryMissing,
}

impl CredentialProvider for LegacyModule {
    fn check(&self, ctx: Ctx, credential: Credential) -> BoxFuture<Verdict> {
        Box::pin(async move {
            let Some(parsed) = parse_credential(credential) else {
                return Verdict::Rejected(RejectReason::Invalid, None);
            };
            match verify(&ctx, parsed).await {
                Ok(verdict) => verdict,
                Err(failure) => {
                    log!(
                        ctx,
                        warn,
                        log_events::VERIFICATION_FAILED,
                        code = failure.code().as_str()
                    );
                    rejected(RejectReason::Invalid, "unavailable")
                }
            }
        })
    }
}

fn parse_credential(credential: Credential) -> Option<ParsedCredential> {
    match credential {
        Credential::Password { user, secret } => Some(parse_password(&user, &secret)),
        Credential::Scheme { name, user, fields } if name == LEGACY_TOKEN_SCHEME => {
            Some(parse_token(&user, &fields))
        }
        _ => None,
    }
}

fn parse_password(user: &str, secret: &Secret<String>) -> ParsedCredential {
    let Ok(canonical) = UserName::normalize(user) else {
        return ParsedCredential::MalformedPassword;
    };
    let Some(decoded) = decode_enc_password(secret.expose()) else {
        return ParsedCredential::MalformedPassword;
    };
    ParsedCredential::Valid {
        user: canonical,
        presented: Presented::Password(sha256(decoded.as_bytes())),
    }
}

fn parse_token(user: &str, fields: &[(String, Secret<String>)]) -> ParsedCredential {
    let Ok(canonical) = UserName::normalize(user) else {
        return ParsedCredential::MalformedToken;
    };
    let Some(token_raw) = unique_field(fields, "t") else {
        return ParsedCredential::MalformedToken;
    };
    let Some(salt_raw) = unique_field(fields, "s") else {
        return ParsedCredential::MalformedToken;
    };
    if salt_raw.is_empty() || salt_raw.len() > MAX_SALT_BYTES {
        return ParsedCredential::MalformedToken;
    }
    let Some(digest) = Md5Digest::from_hex(token_raw) else {
        return ParsedCredential::MalformedToken;
    };
    ParsedCredential::Valid {
        user: canonical,
        presented: Presented::Token {
            salt: salt_raw.to_owned(),
            digest,
        },
    }
}

fn unique_field<'a>(fields: &'a [(String, Secret<String>)], key: &str) -> Option<&'a str> {
    let mut found: Option<&'a str> = None;
    for (name, value) in fields {
        if name != key {
            continue;
        }
        let exposed = value.expose().as_str();
        match found {
            None => found = Some(exposed),
            Some(prev) if prev == exposed => {}
            Some(_) => return None,
        }
    }
    found
}

async fn verify(ctx: &Ctx, parsed: ParsedCredential) -> Fallible<Verdict> {
    let shared = shared_db(ctx)?;
    let holder = crate::state(ctx)?;
    let now = SystemTime::now();
    let worker = ctx.clone();
    ctx.blocking(move || {
        let loaded = holder.module().key(&worker)?;
        let outcome = examine(&worker, holder.module(), &shared, &loaded, &parsed, now)?;
        Ok(match outcome {
            Outcome::Accepted(identity) => Verdict::Recognized(identity),
            Outcome::Malformed => rejected(RejectReason::Invalid, "malformed"),
            Outcome::Unknown => rejected(RejectReason::Invalid, "unknown"),
            Outcome::Mismatch => rejected(RejectReason::Invalid, "mismatch"),
            Outcome::Expired => rejected(RejectReason::Disabled, "expired"),
            Outcome::DirectoryMissing => rejected(RejectReason::Invalid, "directory"),
        })
    })
    .await
    .and_then(std::convert::identity)
}

fn examine(
    ctx: &Ctx,
    module: &LegacyModule,
    shared: &timbre_edge_sqlite::SharedDatabase,
    loaded: &LoadedKey,
    parsed: &ParsedCredential,
    now: SystemTime,
) -> Fallible<Outcome> {
    match parsed {
        ParsedCredential::MalformedPassword => {
            for _ in 0..MIN_CRYPTO_WORK {
                let _ = run_dummy_open(module, loaded);
                let _ = compare_password(module, DUMMY_PLAINTEXT, &DUMMY_SHA256);
            }
            return Ok(Outcome::Malformed);
        }
        ParsedCredential::MalformedToken => {
            for _ in 0..MIN_CRYPTO_WORK {
                let _ = run_dummy_open(module, loaded);
                let _ = compare_token(module, DUMMY_PLAINTEXT, "dummy", &DUMMY_MD5);
            }
            return Ok(Outcome::Malformed);
        }
        ParsedCredential::Valid { .. } => {}
    }

    let ParsedCredential::Valid { user, presented } = parsed else {
        return Ok(Outcome::Malformed);
    };

    let rows = shared
        .get(ctx)?
        .read(|sql| store::secrets_for_user(sql, user, MAX_USER_DEVICES))?;

    if rows.is_empty() {
        for _ in 0..MIN_CRYPTO_WORK {
            let plain = run_dummy_open(module, loaded);
            let _ = match_presented(module, presented, plain.expose());
        }
        return Ok(Outcome::Unknown);
    }

    // Evaluate every stored row for this user rather than short-circuiting on
    // the first match, then pad up to `MIN_CRYPTO_WORK` so response timing
    // hides device position and typical device count.
    let mut matched: Option<(String, String)> = None;
    for row in &rows {
        let aad = secret_aad(user, &row.device_id, &row.key_prefix);
        #[cfg(test)]
        module.work().open();
        if let Ok(plaintext) = open(&loaded.key, &aad, &row.ciphertext) {
            if match_presented(module, presented, plaintext.expose()) && matched.is_none() {
                matched = Some((row.device_id.clone(), row.key_prefix.clone()));
            }
        } else {
            let _ = match_presented(module, presented, DUMMY_PLAINTEXT);
            if module.note_undecryptable(&row.device_id) {
                log!(
                    ctx,
                    warn,
                    log_events::COPY_UNDECRYPTABLE,
                    user = user.as_str(),
                    device = row.device_id.as_str()
                );
            }
        }
    }
    for _ in rows.len()..MIN_CRYPTO_WORK {
        let plain = run_dummy_open(module, loaded);
        let _ = match_presented(module, presented, plain.expose());
    }

    let Some((device_id, key_prefix)) = matched else {
        return Ok(Outcome::Mismatch);
    };

    verify_live_device(ctx, user, &device_id, &key_prefix, now)
}

fn verify_live_device(
    ctx: &Ctx,
    user: &UserName,
    device_id: &str,
    key_prefix: &str,
    now: SystemTime,
) -> Fallible<Outcome> {
    let Some(directory) = ctx.ports().get::<dyn Directory>() else {
        return Ok(Outcome::DirectoryMissing);
    };
    let Some(dir_user) = directory.user(ctx, user)? else {
        return Ok(Outcome::Unknown);
    };
    let Some(device) = find_device(directory.as_ref(), ctx, user, device_id)? else {
        return Ok(Outcome::Unknown);
    };
    // Cross-check the live key prefix so a reissued device whose legacy row was
    // never updated (module disabled or signal error) can never stay valid.
    if device.key_prefix != key_prefix {
        return Ok(Outcome::Mismatch);
    }
    if device.expires.is_some_and(|exp| exp <= now) {
        return Ok(Outcome::Expired);
    }
    Ok(Outcome::Accepted(Identity {
        user: dir_user.name,
        permissions: dir_user.permissions,
        device: Some(device_id.to_owned()),
    }))
}

fn find_device(
    directory: &dyn Directory,
    ctx: &Ctx,
    user: &UserName,
    device_id: &str,
) -> Fallible<Option<DirectoryDevice>> {
    let mut cursor: Option<Cursor> = None;
    for _ in 0..MAX_DEVICE_PAGES {
        let page = directory.devices(
            ctx,
            user,
            PageRequest {
                limit: MAX_PAGE_LIMIT,
                cursor: cursor.as_ref(),
            },
        )?;
        if let Some(found) = page.items.into_iter().find(|dev| dev.id == device_id) {
            return Ok(Some(found));
        }
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(None)
}

fn run_dummy_open(module: &LegacyModule, loaded: &LoadedKey) -> timbre_edge_crypto::ZeroizingBytes {
    #[cfg(test)]
    module.work().open();
    #[cfg(not(test))]
    let _ = module;
    open(&loaded.key, DUMMY_AAD, &loaded.dummy_blob)
        .unwrap_or_else(|_| timbre_edge_crypto::ZeroizingBytes::new(DUMMY_PLAINTEXT.to_vec()))
}

fn match_presented(module: &LegacyModule, presented: &Presented, stored_secret: &[u8]) -> bool {
    match presented {
        Presented::Password(expected) => compare_password(module, stored_secret, expected),
        Presented::Token { salt, digest } => compare_token(module, stored_secret, salt, digest),
    }
}

fn compare_password(module: &LegacyModule, stored_secret: &[u8], expected: &Digest) -> bool {
    #[cfg(test)]
    module.work().comparison();
    #[cfg(not(test))]
    let _ = module;
    sha256(stored_secret).matches(expected)
}

fn compare_token(
    module: &LegacyModule,
    stored_secret: &[u8],
    salt: &str,
    expected: &Md5Digest,
) -> bool {
    #[cfg(test)]
    module.work().comparison();
    #[cfg(not(test))]
    let _ = module;
    md5_pair(stored_secret, salt.as_bytes()).matches(expected)
}

fn rejected(reason: RejectReason, label: &'static str) -> Verdict {
    Verdict::Rejected(reason, RejectDetail::try_new(label))
}
