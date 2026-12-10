//! Domain-separated, length-prefixed AEAD associated data for the provider
//! credential vault.
//!
//! Every variable-length field carries a 32-bit big-endian byte length prefix,
//! and user credentials (`"user"`) are domain-separated from operator secrets
//! (`"admin"`) so a user literally named `"admin"` can never collide with an
//! admin secret row.

const DOMAIN: &[u8] = b"timbre.providers.v1\0";

/// Kind of secret stored in the provider vault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SecretKind {
    /// Per-user linked provider account (`providers_account`).
    User,
    /// Operator-scoped provider secret (`providers_secret`).
    #[cfg(test)]
    Admin,
}

impl SecretKind {
    const fn label(self) -> &'static [u8] {
        match self {
            Self::User => b"user",
            #[cfg(test)]
            Self::Admin => b"admin",
        }
    }
}

/// Build the canonical length-prefixed AAD bytes binding a ciphertext to its
/// kind, owner, provider, host-generated `account_id` (or key name), and
/// monotonic `version`.
pub(crate) fn build_aad(
    kind: SecretKind,
    owner: &str,
    provider: &str,
    account_id: &str,
    version: u64,
) -> Vec<u8> {
    let kind_bytes = kind.label();
    let owner_bytes = owner.as_bytes();
    let prov_bytes = provider.as_bytes();
    let acct_bytes = account_id.as_bytes();

    let cap = DOMAIN.len()
        + 4
        + kind_bytes.len()
        + 4
        + owner_bytes.len()
        + 4
        + prov_bytes.len()
        + 4
        + acct_bytes.len()
        + 8;
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(DOMAIN);
    push_lp(&mut out, kind_bytes);
    push_lp(&mut out, owner_bytes);
    push_lp(&mut out, prov_bytes);
    push_lp(&mut out, acct_bytes);
    out.extend_from_slice(&version.to_be_bytes());
    out
}

fn push_lp(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_prefixed_aad_prevents_admin_and_boundary_collisions() {
        let user_named_admin = build_aad(SecretKind::User, "admin", "sp", "key1", 1);
        let admin_secret = build_aad(SecretKind::Admin, "", "sp", "key1", 1);
        assert_ne!(user_named_admin, admin_secret);

        let a = build_aad(SecretKind::User, "ab", "c", "d", 1);
        let b = build_aad(SecretKind::User, "a", "bc", "d", 1);
        assert_ne!(a, b);

        let v1 = build_aad(SecretKind::User, "alice", "sp", "acct", 1);
        let v2 = build_aad(SecretKind::User, "alice", "sp", "acct", 2);
        assert_ne!(v1, v2);
    }
}
