//! Legacy MD5 digests and constant-time comparison for Subsonic token auth.
//!
//! MD5 is cryptographically broken and exists here solely so `subsonic_legacy`
//! can verify the `t = md5(secret + salt)` scheme of older Subsonic clients.

use crate::aead::hex_nibble;
use ::md5::Digest as _;
use subtle::ConstantTimeEq as _;

/// Length of an MD5 digest in bytes.
pub const MD5_LENGTH: usize = 16;

/// A 16-byte MD5 digest with constant-time comparison and redacted `Debug`.
#[derive(Clone, Copy)]
pub struct Md5Digest([u8; MD5_LENGTH]);

impl Md5Digest {
    /// Wrap raw digest bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; MD5_LENGTH]) -> Self {
        Self(bytes)
    }

    /// The raw digest bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; MD5_LENGTH] {
        &self.0
    }

    /// Parse a strict 32-character ASCII hexadecimal MD5 digest (case-insensitive).
    #[must_use]
    pub fn from_hex(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != MD5_LENGTH * 2 {
            return None;
        }
        let mut out = [0u8; MD5_LENGTH];
        for (dst, &[hi, lo]) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
            *dst = (hex_nibble(hi)? << 4) | hex_nibble(lo)?;
        }
        Some(Self(out))
    }

    /// Compare two digests in constant time.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl std::fmt::Debug for Md5Digest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(timbre_kernel::REDACTED)
    }
}

/// Compute MD5 over two concatenated slices without allocating an intermediate
/// buffer for secret + salt.
#[must_use]
pub fn md5_pair(first: &[u8], second: &[u8]) -> Md5Digest {
    let mut hasher = ::md5::Md5::new();
    hasher.update(first);
    hasher.update(second);
    let mut out = [0u8; MD5_LENGTH];
    out.copy_from_slice(hasher.finalize().as_slice());
    Md5Digest(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc_1321_vector_and_rejects_malformed_hex() {
        let digest = md5_pair(b"sesame", b"c19b2d");
        let expected =
            Md5Digest::from_hex("26719a1196d2a940705a59634eb18eab").expect("valid 32-char hex");
        assert!(digest.matches(&expected));
        let upper = Md5Digest::from_hex("26719A1196D2A940705A59634EB18EAB").expect("uppercase hex");
        assert!(digest.matches(&upper));
        assert!(Md5Digest::from_hex("2671").is_none());
        assert!(Md5Digest::from_hex("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz").is_none());
    }
}
