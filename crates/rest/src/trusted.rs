//! The secret an in-process front shares with the server to vouch for what it verified
//! ([ADR 0099](../../../docs/adr/0099-a-verified-client-certificate-reaches-the-server-in-a-header-only-the-edge-can-set.md),
//! carried in the edge preface since
//! [ADR 0140](../../../docs/adr/0140-a-trusted-proxy-proves-itself-over-the-edge-channel-never-by-address.md)),
//! and the header names the front once used, which no client may send.

/// The header that once held the verified subject's name; dropped from every request.
pub const SUBJECT_HEADER: &str = "x-oss-client-dn";

/// The header that once held the process secret; dropped from every request.
pub const SECRET_HEADER: &str = "x-oss-client-secret";

/// A client address header no client may send; dropped from every request.
pub const ADDR_HEADER: &str = "x-oss-client-addr";

/// The per-process secret. It has no `Debug` or `Display` output of its value.
#[derive(Clone)]
pub struct TrustedSecret(Box<str>);

impl std::fmt::Debug for TrustedSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TrustedSecret(..)")
    }
}

impl TrustedSecret {
    /// A secret of `value`; the front must send the same text.
    #[must_use]
    pub fn new(value: &str) -> Self {
        Self(value.into())
    }

    /// Whether `given` is the secret, comparing every byte of equal-length
    /// inputs without stopping at the first difference.
    #[must_use]
    pub(crate) fn matches_bytes(&self, given: &[u8]) -> bool {
        let (a, b) = (self.0.as_bytes(), given);
        if a.len() != b.len() {
            return false;
        }
        a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}
