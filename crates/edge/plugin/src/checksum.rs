//! SHA-256 executable pinning before spawning a plugin binary.

use crate::failures::PluginFailure;
use sha2::{Digest as _, Sha256};
use std::io::Read as _;
use std::path::Path;
use timbre_kernel::Fallible;

/// Parsed 32-byte SHA-256 digest pin.
#[derive(Clone, Copy, Debug)]
pub struct Sha256Pin([u8; 32]);

impl Sha256Pin {
    /// Parse a 64-character ASCII hex SHA-256 digest (optional `sha256:` prefix).
    ///
    /// # Errors
    /// Returns [`PluginFailure::InvalidConfig`] when the string is not 64 hex chars.
    pub fn parse_hex(raw: &str) -> Fallible<Self> {
        let trimmed = raw.trim();
        let hex = trimmed
            .strip_prefix("sha256:")
            .or_else(|| trimmed.strip_prefix("SHA256:"))
            .unwrap_or(trimmed);
        if hex.len() != 64 {
            return Err(PluginFailure::InvalidConfig {
                reason: format!("expected 64 hex chars for sha256 pin, got {}", hex.len()),
            }
            .boxed());
        }
        let (pairs, _) = hex.as_bytes().as_chunks::<2>();
        if pairs.len() != 32 {
            return Err(PluginFailure::InvalidConfig {
                reason: "invalid sha256 hex length".to_owned(),
            }
            .boxed());
        }
        let mut out = [0u8; 32];
        for (slot, &[hi, lo]) in out.iter_mut().zip(pairs.iter()) {
            let high = decode_nibble(hi)?;
            let low = decode_nibble(lo)?;
            *slot = (high << 4) | low;
        }
        Ok(Self(out))
    }

    /// Format this digest as 64 lowercase hexadecimal characters.
    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }

    /// Constant-time comparison against another 32-byte SHA-256 digest.
    pub fn ct_eq(&self, other: &[u8; 32]) -> bool {
        let mut diff = 0u8;
        for (&a, &b) in self.0.iter().zip(other.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

/// Stream-hash the executable at `path` and verify constant-time equality
/// against `expected_hex`.
///
/// # Errors
/// Returns [`PluginFailure::InvalidConfig`] if `expected_hex` is malformed,
/// [`PluginFailure::SpawnFailed`] if the binary cannot be read, or
/// [`PluginFailure::ChecksumMismatch`] when the computed digest does not match.
pub async fn verify_binary_sha256(path: &Path, expected_hex: &str) -> Fallible {
    let expected = Sha256Pin::parse_hex(expected_hex)?;
    let path_owned = path.to_path_buf();
    let actual = tokio::task::spawn_blocking(move || hash_file_sync(&path_owned))
        .await
        .map_err(|err| {
            PluginFailure::SpawnFailed {
                reason: format!("sha256 verification task failed: {err}"),
            }
            .boxed()
        })??;

    if !expected.ct_eq(&actual) {
        return Err(PluginFailure::ChecksumMismatch {
            path: path.display().to_string(),
            expected: expected.to_hex(),
            actual: encode_hex(&actual),
        }
        .boxed());
    }
    Ok(())
}

/// Compute the SHA-256 digest of a file on disk using a fixed 64 KiB buffer.
///
/// # Errors
/// Returns [`PluginFailure::SpawnFailed`] if the file cannot be opened or read.
pub fn hash_file_sync(path: &Path) -> Fallible<[u8; 32]> {
    let mut file = std::fs::File::open(path).map_err(|err| {
        PluginFailure::SpawnFailed {
            reason: format!("unable to open plugin binary {}: {err}", path.display()),
        }
        .boxed()
    })?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 65_536];
    loop {
        let n = file.read(&mut buf).map_err(|err| {
            PluginFailure::SpawnFailed {
                reason: format!("unable to read plugin binary {}: {err}", path.display()),
            }
            .boxed()
        })?;
        if n == 0 {
            break;
        }
        if let Some(chunk) = buf.get(..n) {
            hasher.update(chunk);
        }
    }
    let digest = hasher.finalize();
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(digest.as_slice());
    Ok(bytes)
}

/// Format a 32-byte digest as 64 lowercase hexadecimal characters.
pub fn encode_hex(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        let hi = usize::from(b >> 4);
        let lo = usize::from(b & 0x0f);
        if let (Some(&c1), Some(&c2)) = (HEX.get(hi), HEX.get(lo)) {
            out.push(char::from(c1));
            out.push(char::from(c2));
        }
    }
    out
}

fn decode_nibble(byte: u8) -> Fallible<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(PluginFailure::InvalidConfig {
            reason: "sha256 pin contains non-hexadecimal character".to_owned(),
        }
        .boxed()),
    }
}
