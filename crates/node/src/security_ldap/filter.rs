//! LDAP search filters: the template an operator writes, the value escaping
//! that keeps a login name or a DN from changing it (RFC 4515), and the BER
//! encoding of the result.

use super::ber::{OCTET, tlv};

/// The most bytes of a filter, after substitution.
pub const MAX_FILTER_BYTES: usize = 2048;
/// The deepest nesting of `&`, `|` and `!`.
const MAX_DEPTH: usize = 8;

/// `value` with `\`, `*`, `(`, `)` and NUL written as hex escapes, so it is
/// only ever a literal inside a filter.
#[must_use]
pub fn escape(value: &str) -> String {
    // ALLOC: one filter value, at most three times the login or DN.
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\5c"),
            '*' => out.push_str("\\2a"),
            '(' => out.push_str("\\28"),
            ')' => out.push_str("\\29"),
            '\0' => out.push_str("\\00"),
            c => out.push(c),
        }
    }
    out
}

/// `template` with every `{0}` replaced by the escaped `value`.
#[must_use]
pub fn fill(template: &str, value: &str) -> String {
    template.replace("{0}", &escape(value))
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b.wrapping_sub(b'0')),
        b'a'..=b'f' => Some(b.wrapping_sub(b'a').wrapping_add(10)),
        b'A'..=b'F' => Some(b.wrapping_sub(b'A').wrapping_add(10)),
        _ => None,
    }
}

/// An assertion value with its `\xx` escapes decoded.
fn unescape(text: &[u8]) -> Option<Vec<u8>> {
    // ALLOC: one assertion value, bounded by the filter.
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while let Some(&b) = text.get(i) {
        if b == b'\\' {
            let hi = hex(*text.get(i.checked_add(1)?)?)?;
            let lo = hex(*text.get(i.checked_add(2)?)?)?;
            out.push(hi.checked_mul(16)?.checked_add(lo)?);
            i = i.checked_add(3)?;
        } else {
            out.push(b);
            i = i.checked_add(1)?;
        }
    }
    Some(out)
}

/// One filter at the start of `text`, and the text after it.
fn parse(text: &[u8], depth: usize) -> Option<(Vec<u8>, &[u8])> {
    if depth > MAX_DEPTH {
        return None;
    }
    let inner = text.strip_prefix(b"(")?;
    let (&first, after) = inner.split_first()?;
    let (encoded, rest) = match first {
        b'&' | b'|' => {
            let mut rest = after;
            // ALLOC: the sub-filters of one filter, bounded by its size.
            let mut parts = Vec::new();
            while rest.first() == Some(&b'(') {
                let (part, next) = parse(rest, depth.checked_add(1)?)?;
                parts.extend(part);
                rest = next;
            }
            if parts.is_empty() {
                return None;
            }
            (tlv(if first == b'&' { 0xa0 } else { 0xa1 }, &parts), rest)
        }
        b'!' => {
            let (part, rest) = parse(after, depth.checked_add(1)?)?;
            (tlv(0xa2, &part), rest)
        }
        _ => {
            let end = inner.iter().position(|b| *b == b')')?;
            let item = &inner[..end];
            let eq = item.iter().position(|b| *b == b'=')?;
            let (attr, value) = (&item[..eq], &item[eq.checked_add(1)?..]);
            if attr.is_empty()
                || !attr
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b';'))
            {
                return None;
            }
            let encoded = if value == b"*" {
                tlv(0x87, attr)
            } else if value.contains(&b'*') {
                // Substrings are not offered: a template wanting one is an error.
                return None;
            } else {
                let mut body = tlv(OCTET, attr);
                body.extend(tlv(OCTET, &unescape(value)?));
                tlv(0xa3, &body)
            };
            (encoded, &inner[end..])
        }
    };
    Some((encoded, rest.strip_prefix(b")")?))
}

/// The BER encoding of `filter`: equality, presence, `&`, `|` and `!`.
/// `None` for anything else, for trailing text, or past [`MAX_FILTER_BYTES`].
#[must_use]
pub fn encode(filter: &str) -> Option<Vec<u8>> {
    if filter.len() > MAX_FILTER_BYTES {
        return None;
    }
    let (encoded, rest) = parse(filter.as_bytes(), 0)?;
    rest.is_empty().then_some(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_escaped_so_it_is_only_a_literal() {
        assert_eq!(escape("a*)(b\\c\0"), "a\\2a\\29\\28b\\5cc\\00");
        assert_eq!(fill("(uid={0})", "*)(uid=*"), "(uid=\\2a\\29\\28uid=\\2a)");
    }

    // docs/specs/security-complete AC-34
    #[test]
    fn an_escaped_value_is_one_equality_assertion() {
        let want = encode("(uid=*)(uid=*)").is_none();
        assert!(want, "an unescaped injection is not a filter");
        let one = encode(&fill("(uid={0})", "*)(uid=*")).expect("a filter");
        // 0xa3 equality, the attribute, then the whole text as the value.
        assert_eq!(one[0], 0xa3);
        assert!(one.windows(8).any(|w| w == b"*)(uid=*"));
    }

    #[test]
    fn the_forms_are_encoded_and_the_rest_refused() {
        assert!(encode("(uid=alice)").is_some());
        assert!(encode("(&(objectClass=person)(|(uid=a)(uid=b)))").is_some());
        assert!(encode("(!(uid=a))").is_some());
        assert!(encode("(uid=*)").is_some());
        assert_eq!(encode("(cn=a\\2ab)"), encode("(cn=a\\2Ab)"));
        for bad in [
            "",
            "uid=a",
            "(uid=a",
            "(uid=a))",
            "(uid=a*b)",
            "(=a)",
            "(u id=a)",
            "(&)",
            "(uid>=a)",
            "(uid=\\zz)",
            "(uid=\\2)",
        ] {
            assert!(encode(bad).is_none(), "{bad}");
        }
        let deep = format!("{}(uid=a){}", "(!".repeat(12), ")".repeat(12));
        assert!(encode(&deep).is_none(), "nesting is bounded");
        assert!(encode(&format!("(uid={})", "a".repeat(MAX_FILTER_BYTES))).is_none());
    }
}
