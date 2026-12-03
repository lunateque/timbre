//! The crypto edge: random secrets, SHA-256 and HMAC-SHA256 digests, legacy
//! MD5 digests, 256-bit `XChaCha20-Poly1305` AEAD, constant-time comparison
//! and canonical base32 text encoding.

#![warn(missing_docs)]

pub mod aead;
pub mod base32;
mod digest;
pub mod failures;
mod hmac;
pub mod md5;
mod random;

pub use aead::{AEAD_KEY_LENGTH, AeadKey, ZeroizingBytes, open, seal};
pub use digest::{Digest, sha256};
pub use hmac::hmac_sha256;
pub use md5::{MD5_LENGTH, Md5Digest, md5_pair};
pub use random::random_bytes;
