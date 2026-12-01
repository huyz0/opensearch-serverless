//! The header pair an in-process front uses to hand the server a verified
//! client-certificate subject
//! ([ADR 0099](../../../docs/adr/0099-a-verified-client-certificate-reaches-the-server-in-a-header-only-the-edge-can-set.md)).

/// The header holding the verified subject's name.
pub const SUBJECT_HEADER: &str = "x-oss-client-dn";

/// The header holding the process secret that vouches for the subject.
pub const SECRET_HEADER: &str = "x-oss-client-secret";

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
    pub(crate) fn matches(&self, given: &str) -> bool {
        let (a, b) = (self.0.as_bytes(), given.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}
