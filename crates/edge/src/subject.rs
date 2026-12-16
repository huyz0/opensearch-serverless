//! The name a verified client certificate carries
//! ([ADR 0099](../../../docs/adr/0099-a-verified-client-certificate-reaches-the-server-in-a-header-only-the-edge-can-set.md)):
//! the value of one subject attribute, or nothing when it is not one the
//! server can safely take as a name.

use x509_parser::prelude::{FromDer, X509Certificate};

/// The longest name sent, in bytes.
pub(crate) const MAX_NAME_BYTES: usize = 128;

/// The attribute's object identifier, for the names a setting may use.
fn oid_of(attribute: &str) -> Option<&'static str> {
    Some(match attribute {
        "CN" => "2.5.4.3",
        "C" => "2.5.4.6",
        "L" => "2.5.4.7",
        "ST" => "2.5.4.8",
        "O" => "2.5.4.10",
        "OU" => "2.5.4.11",
        _ => return None,
    })
}

/// The setting value that names the user by the whole subject DN
/// ([ADR 0144](../../../docs/adr/0144-a-client-certificate-can-name-its-user-by-the-whole-subject-dn.md)).
pub(crate) const DN: &str = "DN";

/// Whether `attribute` is one this module can read, or [`DN`].
pub(crate) fn known(attribute: &str) -> bool {
    attribute == DN || oid_of(attribute).is_some()
}

/// The value of the one `attribute` in the subject of `der`, when there is
/// exactly one, it shares its RDN with no other attribute, is UTF-8, is not
/// empty, has no surrounding whitespace or control character and is at most
/// [`MAX_NAME_BYTES`] bytes.
pub(crate) fn name_of(der: &[u8], attribute: &str) -> Option<String> {
    let want = oid_of(attribute)?;
    let (_, cert) = X509Certificate::from_der(der).ok()?;
    let mut found = None;
    for rdn in cert.subject().iter() {
        let mut values = rdn.iter();
        let mut in_rdn = 0usize;
        for atv in values.by_ref() {
            in_rdn = in_rdn.saturating_add(1);
            if atv.attr_type().to_id_string() == want {
                if found.is_some() {
                    return None;
                }
                // ALLOC: one name per connection, at most the certificate's subject value.
                found = Some(atv.as_str().ok()?.to_owned());
            }
        }
        if found.is_some() && in_rdn > 1 {
            return None;
        }
    }
    let name = found?;
    let acceptable = !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name.trim() == name
        && !name.chars().any(char::is_control);
    acceptable.then_some(name)
}

#[cfg(test)]
mod tests;
