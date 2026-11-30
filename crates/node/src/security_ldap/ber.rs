//! The BER subset LDAP v3 messages use: definite lengths, the tags below, and
//! nothing else. Anything outside it is a refusal, never a guess
//! ([ADR 0094](../../../../docs/adr/0094-ldap-authentication-is-a-bounded-native-bind-and-search.md)).

/// A universal INTEGER.
pub const INTEGER: u8 = 0x02;
/// A universal OCTET STRING.
pub const OCTET: u8 = 0x04;
/// A universal ENUMERATED.
pub const ENUMERATED: u8 = 0x0a;
/// A universal SEQUENCE.
pub const SEQUENCE: u8 = 0x30;
/// A universal SET.
pub const SET: u8 = 0x31;

/// Appends a definite length.
// ARITH: `len` is the size of a value this module built, a few KiB at most.
#[allow(clippy::arithmetic_side_effects)]
fn length(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(u8::try_from(len).unwrap_or(0));
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        out.push(0x80 | u8::try_from(bytes.len() - skip).unwrap_or(0));
        out.extend_from_slice(&bytes[skip..]);
    }
}

/// One element: `tag`, the length of `body`, then `body`.
#[must_use]
pub fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    // ALLOC: one outgoing message, bounded by the settings and the escaped login (at most 4 KiB).
    let mut out = Vec::with_capacity(body.len().saturating_add(6));
    out.push(tag);
    length(body.len(), &mut out);
    out.extend_from_slice(body);
    out
}

/// A non-negative INTEGER or ENUMERATED value.
#[must_use]
pub fn int(tag: u8, value: u32) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let skip = bytes.iter().take_while(|b| **b == 0).count().min(3);
    // ARITH: `skip` is at most 3.
    #[allow(clippy::arithmetic_side_effects)]
    let mut body = bytes[skip..].to_vec();
    if body.first().is_some_and(|b| *b >= 0x80) {
        body.insert(0, 0);
    }
    tlv(tag, &body)
}

/// An OCTET STRING.
#[must_use]
pub fn octets(value: &[u8]) -> Vec<u8> {
    tlv(OCTET, value)
}

/// One decoded element: its tag, its content, and the bytes after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Element<'a> {
    /// The tag byte.
    pub tag: u8,
    /// The content.
    pub body: &'a [u8],
    /// What follows the element.
    pub rest: &'a [u8],
}

/// The element at the start of `bytes`: a one-byte tag and a definite length
/// of at most four bytes. `None` for a truncated, indefinite or multi-byte-tag
/// element.
#[must_use]
pub fn element(bytes: &[u8]) -> Option<Element<'_>> {
    let (&tag, rest) = bytes.split_first()?;
    if tag & 0x1f == 0x1f {
        return None;
    }
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        (len, &rest[n..])
    };
    (rest.len() >= len).then(|| Element {
        tag,
        body: &rest[..len],
        rest: &rest[len..],
    })
}

/// The unsigned value of an INTEGER or ENUMERATED body, if it fits a `u32`.
#[must_use]
pub fn uint(body: &[u8]) -> Option<u32> {
    if body.is_empty() || body.len() > 5 || body.first().is_some_and(|b| *b >= 0x80) {
        return None;
    }
    let value = body.iter().try_fold(0u64, |acc, b| {
        acc.checked_mul(256)?.checked_add(u64::from(*b))
    })?;
    u32::try_from(value).ok()
}

/// The elements of a constructed body, or `None` if one is malformed.
#[must_use]
pub fn children(mut body: &[u8]) -> Option<Vec<Element<'_>>> {
    // ALLOC: the elements of one answer, bounded by its 64 KiB.
    let mut out = Vec::new();
    while !body.is_empty() {
        let e = element(body)?;
        body = e.rest;
        out.push(e);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_back() {
        for v in [0, 1, 127, 128, 255, 256, 65_535, 70_000, u32::MAX] {
            let e = int(INTEGER, v);
            let got = element(&e).expect("element");
            assert_eq!((got.tag, uint(got.body)), (INTEGER, Some(v)), "{v}");
            assert!(got.rest.is_empty());
        }
        let long = vec![7u8; 300];
        let e = octets(&long);
        assert_eq!(&e[..4], &[OCTET, 0x82, 1, 44]);
        assert_eq!(element(&e).expect("element").body, &long[..]);
        let two = [octets(b"a"), octets(b"bc")].concat();
        let kids = children(&two).expect("two");
        assert_eq!((kids[0].body, kids[1].body), (&b"a"[..], &b"bc"[..]));
    }

    #[test]
    fn what_is_outside_the_subset_is_refused() {
        assert!(element(&[]).is_none());
        assert!(element(&[0x04]).is_none());
        assert!(element(&[0x04, 0x05, 1]).is_none(), "truncated");
        assert!(element(&[0x04, 0x80]).is_none(), "indefinite length");
        assert!(
            element(&[0x04, 0x85, 0, 0, 0, 0, 1, 0]).is_none(),
            "a five-byte length"
        );
        assert!(element(&[0x1f, 0x01, 0x00]).is_none(), "a multi-byte tag");
        assert!(children(&[0x04, 0x01]).is_none());
        assert_eq!(uint(&[]), None);
        assert_eq!(uint(&[0x80]), None, "negative");
        assert_eq!(uint(&[1, 0, 0, 0, 0, 0]), None);
    }
}
