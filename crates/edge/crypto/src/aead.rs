//! Authenticated 256-bit symmetric encryption (`XChaCha20-Poly1305`) for
//! recoverable secrets stored at rest by legacy compatibility modules.
//!
//! `XChaCha20-Poly1305` uses a 256-bit key and a 192-bit random nonce drawn
//! from the operating system per seal, avoiding nonce-reuse hazards without
//! persisted counters and running in portable pure Rust on every CPU.

use crate::failures::CryptoFailure;
use crate::random::random_bytes;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use timbre_kernel::{Fallible, Secret};
use zeroize::Zeroize as _;

/// Length of an AEAD key in bytes (256 bits).
pub const AEAD_KEY_LENGTH: usize = 32;
/// Length of an `XChaCha20-Poly1305` nonce in bytes (192 bits).
const NONCE_LENGTH: usize = 24;
/// Minimum valid sealed blob length: 24-byte nonce + 16-byte Poly1305 tag.
const MIN_SEALED_LENGTH: usize = NONCE_LENGTH + 16;

/// A 256-bit symmetric AEAD key. Never prints its contents in `Debug` and
/// wipes key material from memory on drop.
#[derive(Clone)]
pub struct AeadKey([u8; AEAD_KEY_LENGTH]);

impl Drop for AeadKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Decrypted plaintext bytes that wipe themselves on drop and redact `Debug`.
pub struct ZeroizingBytes(Vec<u8>);

impl ZeroizingBytes {
    /// Wrap sensitive bytes so they are wiped when dropped.
    #[must_use]
    pub const fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Borrow the underlying plaintext slice.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for ZeroizingBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(timbre_kernel::REDACTED)
    }
}

impl AeadKey {
    /// Wrap raw 32-byte key material.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; AEAD_KEY_LENGTH]) -> Self {
        Self(bytes)
    }

    /// Generate a fresh random 256-bit key from the operating system.
    ///
    /// # Errors
    /// Returns `crypto.random_failed` if the OS RNG fails.
    pub fn generate() -> Fallible<Self> {
        Ok(Self(random_bytes()?))
    }

    /// Parse a strict 64-character ASCII hexadecimal key (case-insensitive).
    ///
    /// # Errors
    /// Returns `crypto.encoding_invalid` for any other length or byte.
    pub fn from_hex(text: &str) -> Fallible<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != AEAD_KEY_LENGTH * 2 {
            return Err(CryptoFailure::EncodingInvalid.boxed());
        }
        let mut out = [0u8; AEAD_KEY_LENGTH];
        for (dst, &[hi, lo]) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
            let (Some(h), Some(l)) = (hex_nibble(hi), hex_nibble(lo)) else {
                return Err(CryptoFailure::EncodingInvalid.boxed());
            };
            *dst = (h << 4) | l;
        }
        Ok(Self(out))
    }

    /// Render the key as 64 lowercase ASCII hex characters for a key file.
    #[must_use]
    pub fn to_hex(&self) -> Secret<String> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(AEAD_KEY_LENGTH * 2);
        for &byte in &self.0 {
            if let (Some(&hi), Some(&lo)) = (
                HEX.get(usize::from(byte >> 4)),
                HEX.get(usize::from(byte & 0x0f)),
            ) {
                out.push(char::from(hi));
                out.push(char::from(lo));
            }
        }
        Secret::new(out)
    }
}

impl std::fmt::Debug for AeadKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(timbre_kernel::REDACTED)
    }
}

/// Encrypt `plaintext` bound to `aad` under `key`, returning `nonce || ciphertext || tag`.
///
/// # Errors
/// Returns `crypto.random_failed` or `crypto.seal_failed`.
pub fn seal(key: &AeadKey, aad: &[u8], plaintext: &[u8]) -> Fallible<Vec<u8>> {
    let nonce_bytes: [u8; NONCE_LENGTH] = random_bytes()?;
    let cipher = XChaCha20Poly1305::new(&key.0.into());
    let nonce = XNonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| CryptoFailure::SealFailed.boxed())?;
    let mut blob = Vec::with_capacity(NONCE_LENGTH.saturating_add(ciphertext.len()));
    blob.extend_from_slice(&nonce_bytes);
    blob.extend_from_slice(&ciphertext);
    Ok(blob)
}

/// Authenticate and decrypt a blob produced by [`seal`] with the matching `key` and `aad`.
///
/// # Errors
/// Returns `crypto.open_failed` if the blob is truncated, modified, or uses a different key or AAD.
pub fn open(key: &AeadKey, aad: &[u8], blob: &[u8]) -> Fallible<ZeroizingBytes> {
    if blob.len() < MIN_SEALED_LENGTH {
        return Err(CryptoFailure::OpenFailed.boxed());
    }
    let Some((nonce_slice, ciphertext)) = blob.split_at_checked(NONCE_LENGTH) else {
        return Err(CryptoFailure::OpenFailed.boxed());
    };
    let nonce_bytes: [u8; NONCE_LENGTH] = nonce_slice
        .try_into()
        .map_err(|_| CryptoFailure::OpenFailed.boxed())?;
    let cipher = XChaCha20Poly1305::new(&key.0.into());
    let nonce = XNonce::from(nonce_bytes);
    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map(ZeroizingBytes::new)
        .map_err(|_| CryptoFailure::OpenFailed.boxed())
}

pub(crate) const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_round_trips_and_rejects_wrong_key_aad_or_tamper() {
        let key = AeadKey::generate().expect("key");
        let other = AeadKey::generate().expect("other key");
        let aad = b"subsonic_legacy:v1:alice:dev1";
        let blob = seal(&key, aad, b"top-secret").expect("seal");
        assert_eq!(
            open(&key, aad, &blob).expect("open").expose(),
            b"top-secret"
        );

        assert!(open(&other, aad, &blob).is_err(), "wrong key fails");
        assert!(
            open(&key, b"subsonic_legacy:v1:bob:dev1", &blob).is_err(),
            "wrong aad fails"
        );
        let mut tampered = blob.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(open(&key, aad, &tampered).is_err(), "bit flip fails");
        assert!(
            open(&key, aad, &blob[..10]).is_err(),
            "truncated blob fails"
        );

        let parsed = AeadKey::from_hex(key.to_hex().expose()).expect("hex round trip");
        assert_eq!(
            open(&parsed, aad, &blob).expect("hex key opens").expose(),
            b"top-secret"
        );
        assert_eq!(format!("{key:?}"), timbre_kernel::REDACTED);
    }
}
