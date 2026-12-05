//! The tenant a request names: one shared raw-header parser keeps admission,
//! authorization and handler checks consistent.

/// The longest tenant name a request may carry.
pub const MAX_TENANT_BYTES: usize = 256;

/// What a request names as its tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestedTenant<'a> {
    /// No `securitytenant` header.
    Absent,
    /// The header's value, verbatim (it may be empty).
    Named(&'a str),
    /// A header that cannot be read as one tenant: repeated, not UTF-8, too
    /// long or holding a control character.
    Malformed,
}

/// The tenant among the raw values of the `securitytenant` header.
pub(crate) fn requested<'a>(values: &[&'a [u8]]) -> RequestedTenant<'a> {
    match values {
        [] => RequestedTenant::Absent,
        [one] => match std::str::from_utf8(one) {
            Ok(s) if s.len() <= MAX_TENANT_BYTES && !s.chars().any(char::is_control) => {
                RequestedTenant::Named(s)
            }
            _ => RequestedTenant::Malformed,
        },
        _ => RequestedTenant::Malformed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_clean_value_is_the_tenant() {
        assert_eq!(requested(&[]), RequestedTenant::Absent);
        assert_eq!(requested(&[b""]), RequestedTenant::Named(""));
        assert_eq!(requested(&[b"team-a"]), RequestedTenant::Named("team-a"));
        assert_eq!(requested(&[b" a"]), RequestedTenant::Named(" a"));
    }

    #[test]
    fn anything_else_is_malformed() {
        let long = vec![b'a'; MAX_TENANT_BYTES + 1];
        let ok = vec![b'a'; MAX_TENANT_BYTES];
        assert_eq!(
            requested(&[&ok]),
            RequestedTenant::Named(std::str::from_utf8(&ok).unwrap())
        );
        for bad in [
            &[b"a".as_slice(), b"a"][..],
            &[&[0xff, 0xfe][..]][..],
            &[&long[..]][..],
            &[b"a\0b".as_slice()][..],
            &[b"a\tb".as_slice()][..],
        ] {
            assert_eq!(requested(bad), RequestedTenant::Malformed, "{bad:?}");
        }
    }
}
