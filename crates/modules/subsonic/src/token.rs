//! Stateless HMAC-SHA256 authenticated `transcodeParams` tokens for
//! `getTranscodeDecision` and `getTranscodeStream`.
//!
//! Binding the parameters to an explicit domain separator, the authenticated
//! user, canonical track id, expiration timestamp, and an ephemeral per-process
//! 256-bit key prevents cross-user, cross-track, or indefinite replay without
//! holding server-side session state.

use std::time::{SystemTime, UNIX_EPOCH};
use timbre_edge_crypto::{Digest, base32, hmac_sha256, random_bytes};
use timbre_kernel::Fallible;
use timbre_kernel::identity::UserName;
use timbre_kernel::media::TargetCodec;

/// Domain separation prefix for `transcodeParams` HMAC calculations.
const DOMAIN_TAG: &[u8] = b"timbre.subsonic.transcode.v1";
/// Token lifetime in seconds (6 hours).
const TOKEN_TTL_SECS: u64 = 6 * 3_600;

/// Ephemeral 256-bit process key for signing `transcodeParams`.
pub(crate) struct TokenKey([u8; 32]);

impl TokenKey {
    pub(crate) fn generate() -> Fallible<Self> {
        Ok(Self(random_bytes()?))
    }

    /// Issue a signed, expiring `transcodeParams` string for one `(user, track)` decision.
    #[must_use]
    pub(crate) fn sign(&self, user: &UserName, track_id: &str, params: &TranscodeSpec) -> String {
        self.sign_at(user, track_id, params, now_unix_secs())
    }

    #[must_use]
    fn sign_at(
        &self,
        user: &UserName,
        track_id: &str,
        params: &TranscodeSpec,
        now_secs: u64,
    ) -> String {
        let exp = now_secs.saturating_add(TOKEN_TTL_SECS);
        let body = format!(
            "v1:{exp}:{}:{}:{}:{}",
            codec_tag(params.codec),
            params.bitrate_kbps,
            params.sample_rate,
            params.channels
        );
        let tag = compute_mac(&self.0, user.as_str(), track_id, &body);
        format!("{body}:{}", base32::encode(tag.as_bytes()))
    }

    /// Verify and decode a `transcodeParams` string for `(user, track_id)`.
    #[must_use]
    pub(crate) fn verify(
        &self,
        user: &UserName,
        track_id: &str,
        token: &str,
    ) -> Option<TranscodeSpec> {
        self.verify_at(user, track_id, token, now_unix_secs())
    }

    #[must_use]
    fn verify_at(
        &self,
        user: &UserName,
        track_id: &str,
        token: &str,
        now_secs: u64,
    ) -> Option<TranscodeSpec> {
        if token.len() > 256 {
            return None;
        }
        let (body, encoded_mac) = token.rsplit_once(':')?;
        let mac_bytes = base32::decode(encoded_mac).ok()?;
        let presented = Digest::from_slice(&mac_bytes)?;
        let expected = compute_mac(&self.0, user.as_str(), track_id, body);
        if !presented.matches(&expected) {
            return None;
        }
        let mut parts = body.split(':');
        if parts.next()? != "v1" {
            return None;
        }
        let exp: u64 = parts.next()?.parse().ok()?;
        if now_secs > exp {
            return None;
        }
        let codec = parse_codec_tag(parts.next()?)?;
        let bitrate_kbps: u32 = parts.next()?.parse().ok()?;
        let sample_rate: u32 = parts.next()?.parse().ok()?;
        let channels: u8 = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(TranscodeSpec {
            codec,
            bitrate_kbps,
            sample_rate,
            channels,
        })
    }
}

/// Length-prefixed canonical MAC input so no field boundary is ambiguous.
fn compute_mac(key: &[u8; 32], user: &str, track_id: &str, body: &str) -> Digest {
    let mut msg =
        Vec::with_capacity(DOMAIN_TAG.len() + 12 + user.len() + track_id.len() + body.len());
    msg.extend_from_slice(DOMAIN_TAG);
    for field in [user.as_bytes(), track_id.as_bytes(), body.as_bytes()] {
        let len = u32::try_from(field.len()).unwrap_or(u32::MAX);
        msg.extend_from_slice(&len.to_be_bytes());
        msg.extend_from_slice(field);
    }
    hmac_sha256(key, &msg)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Validated transcoding parameters encoded inside `transcodeParams`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TranscodeSpec {
    pub(crate) codec: TargetCodec,
    pub(crate) bitrate_kbps: u32,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u8,
}

const fn codec_tag(codec: TargetCodec) -> &'static str {
    match codec {
        TargetCodec::Opus => "opus",
        TargetCodec::Mp3 => "mp3",
        TargetCodec::Aac => "aac",
    }
}

fn parse_codec_tag(tag: &str) -> Option<TargetCodec> {
    match tag {
        "opus" => Some(TargetCodec::Opus),
        "mp3" => Some(TargetCodec::Mp3),
        "aac" => Some(TargetCodec::Aac),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_token_verifies_only_for_matching_user_track_and_ttl() {
        let key = TokenKey::generate().expect("key");
        let alice = UserName::normalize("alice").expect("alice");
        let bob = UserName::normalize("bob").expect("bob");
        let spec = TranscodeSpec {
            codec: TargetCodec::Opus,
            bitrate_kbps: 128,
            sample_rate: 48_000,
            channels: 2,
        };
        let issued_at = 1_700_000_000;
        let token = key.sign_at(&alice, "42", &spec, issued_at);
        assert_eq!(key.verify_at(&alice, "42", &token, issued_at), Some(spec));
        assert_eq!(
            key.verify_at(&alice, "42", &token, issued_at + TOKEN_TTL_SECS),
            Some(spec)
        );
        assert_eq!(
            key.verify_at(&alice, "42", &token, issued_at + TOKEN_TTL_SECS + 1),
            None
        );
        assert_eq!(key.verify_at(&bob, "42", &token, issued_at), None);
        assert_eq!(key.verify_at(&alice, "43", &token, issued_at), None);
        assert_eq!(
            key.verify_at(&alice, "42", &format!("{token}a"), issued_at),
            None
        );
    }
}
