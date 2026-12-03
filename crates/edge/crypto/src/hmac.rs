//! RFC 2104 HMAC-SHA256 over the crate's existing `sha2` and `subtle` crates.
//!
//! Used to authenticate short-lived opaque protocol tokens (such as
//! OpenSubsonic `transcodeParams`) against a per-process 256-bit key without
//! holding unbounded server-side session state.

use crate::digest::Digest;
use sha2::Digest as _;
use zeroize::Zeroize as _;

const BLOCK_SIZE: usize = 64;

/// Compute HMAC-SHA256 over `message` under `key`.
#[must_use]
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> Digest {
    let mut block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = sha2::Sha256::digest(key);
        if let Some(dst) = block.get_mut(..hashed.len()) {
            dst.copy_from_slice(hashed.as_slice());
        }
    } else if let Some(dst) = block.get_mut(..key.len()) {
        dst.copy_from_slice(key);
    }

    let mut ipad = [0u8; BLOCK_SIZE];
    let mut opad = [0u8; BLOCK_SIZE];
    for ((&k, i), o) in block.iter().zip(&mut ipad).zip(&mut opad) {
        *i = k ^ 0x36;
        *o = k ^ 0x5c;
    }

    let mut inner = sha2::Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_digest = inner.finalize();

    let mut outer = sha2::Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let final_digest = outer.finalize();

    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(final_digest.as_slice());
    block.zeroize();
    ipad.zeroize();
    opad.zeroize();
    Digest::from_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_rfc_4231_test_case_2() {
        let tag = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        let expected = Digest::from_bytes([
            0x5b, 0xdc, 0xc1, 0x46, 0xbf, 0x60, 0x75, 0x4e, 0x6a, 0x04, 0x24, 0x26, 0x08, 0x95,
            0x75, 0xc7, 0x5a, 0x00, 0x3f, 0x08, 0x9d, 0x27, 0x39, 0x83, 0x9d, 0xec, 0x58, 0xb9,
            0x64, 0xec, 0x38, 0x43,
        ]);
        assert!(tag.matches(&expected));
    }
}
