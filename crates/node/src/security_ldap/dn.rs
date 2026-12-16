//! The first RDN of a distinguished name (RFC 4514), for roles named by a group's DN
//! ([ADR 0142](../../../../docs/adr/0142-ldap-starttls-failover-nested-groups-and-attribute-roles.md)).

/// The value of the first RDN of `dn` when `dn` is a well-formed DN and its first RDN has the
/// single attribute type `name` (compared without regard to case); `None` otherwise, which
/// includes a value that is not a DN, a multi-valued first RDN and a `#hex` value.
#[must_use]
pub fn first_value(dn: &str, name: &str) -> Option<String> {
    let rdns = split(dn, b',')?;
    let mut first = None;
    for (i, rdn) in rdns.iter().enumerate() {
        let parts = split(rdn, b'+')?;
        for part in &parts {
            let (kind, value) = part.split_once('=')?;
            if !is_type(kind.trim()) {
                return None;
            }
            if i == 0 && parts.len() == 1 {
                first = Some((kind.trim(), value.trim()));
            }
        }
    }
    let (kind, value) = first?;
    if !kind.eq_ignore_ascii_case(name) || value.starts_with('#') {
        return None;
    }
    unescape(value)
}

/// Whether `dn` parses as a distinguished name: one or more `type=value` RDNs.
#[must_use]
pub fn is_dn(dn: &str) -> bool {
    split(dn, b',').is_some_and(|rdns| {
        rdns.iter().all(|rdn| {
            split(rdn, b'+').is_some_and(|parts| {
                parts
                    .iter()
                    .all(|p| p.split_once('=').is_some_and(|(k, _)| is_type(k.trim())))
            })
        })
    })
}

/// `text` split at every `sep` that no backslash escapes; `None` for an empty piece or a
/// trailing backslash.
fn split(text: &str, sep: u8) -> Option<Vec<&str>> {
    // ALLOC: one entry per RDN of one bounded role value.
    let mut out = Vec::new();
    let (bytes, mut start, mut i) = (text.as_bytes(), 0, 0);
    while let Some(&b) = bytes.get(i) {
        if b == b'\\' {
            i = i.checked_add(2)?;
            if i > bytes.len() {
                return None;
            }
            continue;
        }
        if b == sep {
            out.push(text.get(start..i)?);
            start = i.checked_add(1)?;
        }
        i = i.checked_add(1)?;
    }
    out.push(text.get(start..)?);
    (!out.iter().any(|p| p.trim().is_empty())).then_some(out)
}

/// An attribute type: a name (`cn`, `ou-x`) or a dotted OID.
fn is_type(kind: &str) -> bool {
    let b = kind.as_bytes();
    let name = b.first().is_some_and(u8::is_ascii_alphabetic)
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-');
    let oid = !b.is_empty() && b.iter().all(|c| c.is_ascii_digit() || *c == b'.');
    name || oid
}

/// `value` with RFC 4514 escapes (`\,` and `\XX` hex pairs) resolved; `None` when an escape
/// is malformed or the bytes are not UTF-8.
fn unescape(value: &str) -> Option<String> {
    // ALLOC: one role name, bounded by the value.
    let mut out = Vec::with_capacity(value.len());
    let mut bytes = value.bytes();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        let c = bytes.next()?;
        if c.is_ascii_hexdigit() {
            let d = bytes.next().filter(u8::is_ascii_hexdigit)?;
            let hex = |x: u8| {
                char::from(x)
                    .to_digit(16)
                    .and_then(|v| u8::try_from(v).ok())
            };
            out.push(hex(c)?.checked_mul(16)?.checked_add(hex(d)?)?);
        } else {
            out.push(c);
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/security-parity AC-33
    #[test]
    fn the_first_rdn_names_the_role_only_when_it_is_the_single_role_name_type() {
        assert_eq!(
            first_value("cn=admins,ou=groups,dc=x", "cn"),
            Some("admins".into())
        );
        assert_eq!(first_value("CN=Admins, OU=g", "cn"), Some("Admins".into()));
        assert_eq!(first_value(r"cn=a\,b,dc=x", "cn"), Some("a,b".into()));
        assert_eq!(first_value(r"cn=caf\C3\A9,dc=x", "cn"), Some("café".into()));
        assert_eq!(first_value("ou=admins,dc=x", "cn"), None, "another type");
        assert_eq!(first_value("cn=a+uid=b,dc=x", "cn"), None, "multi-valued");
        assert_eq!(first_value("cn=#04024869,dc=x", "cn"), None, "hex value");
        assert_eq!(first_value("admins", "cn"), None, "not a DN");
        assert_eq!(first_value("cn=a,,dc=x", "cn"), None, "empty RDN");
        assert_eq!(first_value(r"cn=a\", "cn"), None, "trailing escape");
        assert_eq!(
            first_value(r"cn=a\zz", "cn"),
            Some("azz".into()),
            "an escaped letter"
        );
        assert_eq!(first_value(r"cn=a\F", "cn"), None, "half a hex pair");
        assert_eq!(first_value("2.5.4.3=x,dc=y", "2.5.4.3"), Some("x".into()));
        assert!(is_dn("cn=a+uid=b,dc=x") && is_dn("cn=x"));
        assert!(!is_dn("admins") && !is_dn("=x") && !is_dn("c n=x") && !is_dn("cn=x,"));
    }
}
