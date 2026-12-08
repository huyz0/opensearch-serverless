//! A verified client certificate's whole subject, printed as Java's `X500Principal.getName()`
//! prints it (RFC 2253), for `OSS_SECURITY_CLIENTCERT_USERNAME_ATTRIBUTE=DN`
//! ([ADR 0144](../../../docs/adr/0144-a-client-certificate-can-name-its-user-by-the-whole-subject-dn.md)).
//! Recorded Java output pins every rule (`fixtures/security/x500-names.tsv`).

use std::fmt::Write as _;

use x509_parser::prelude::{FromDer, X509Certificate, X509Name};

/// The longest DN sent, in bytes, after escaping.
pub(crate) const MAX_DN_BYTES: usize = 512;

/// The attribute types Java prints by keyword; every other type is its dotted OID.
fn keyword(oid: &str) -> Option<&'static str> {
    Some(match oid {
        "2.5.4.3" => "CN",
        "2.5.4.6" => "C",
        "2.5.4.7" => "L",
        "2.5.4.8" => "ST",
        "2.5.4.9" => "STREET",
        "2.5.4.10" => "O",
        "2.5.4.11" => "OU",
        "0.9.2342.19200300.100.1.25" => "DC",
        "0.9.2342.19200300.100.1.1" => "UID",
        _ => return None,
    })
}

/// The subject DN of the certificate `der`, or nothing when it is not one the server can
/// safely take as a name.
pub(crate) fn dn_of(der: &[u8]) -> Option<String> {
    let (_, cert) = X509Certificate::from_der(der).ok()?;
    print(cert.subject())
}

/// `name` printed as `X500Principal.getName()` prints it: RDNs last first, `,` between them,
/// `+` between the values of one RDN in encoded order. Nothing when the name is empty, a value
/// does not decode in its string type, the result holds a control or line-separator character,
/// or it is over [`MAX_DN_BYTES`].
pub(crate) fn print(name: &X509Name<'_>) -> Option<String> {
    // ALLOC: one entry per RDN of the subject, read once per connection.
    let rdns: Vec<_> = name.iter().collect();
    if rdns.is_empty() {
        return None;
    }
    // ALLOC: one DN per connection, at most MAX_DN_BYTES plus one value.
    let mut out = String::with_capacity(128);
    for (i, rdn) in rdns.iter().rev().enumerate() {
        if i > 0 {
            out.push(',');
        }
        for (j, atv) in rdn.iter().enumerate() {
            if j > 0 {
                out.push('+');
            }
            let oid = atv.attr_type().to_id_string();
            let value = atv.attr_value();
            let id = identifier(&value.header)?;
            match keyword(&oid) {
                Some(word) => {
                    out.push_str(word);
                    out.push('=');
                    match text(id, value.data)? {
                        Some(s) => escape(&s, &mut out),
                        None => hex(id, value.data, &mut out)?,
                    }
                }
                None => {
                    out.push_str(&oid);
                    out.push('=');
                    hex(id, value.data, &mut out)?;
                }
            }
            if out.len() > MAX_DN_BYTES {
                return None;
            }
        }
    }
    let unsafe_char = out
        .chars()
        .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}');
    (!unsafe_char && out.len() <= MAX_DN_BYTES).then_some(out)
}

/// The DER identifier byte of a value's `header`: class, constructed bit and a tag number
/// under 31 (no attribute value uses the long form).
fn identifier(header: &x509_parser::der_parser::asn1_rs::Header<'_>) -> Option<u8> {
    let tag = u8::try_from(header.tag().0).ok().filter(|t| *t < 31)?;
    let class = (header.class() as u8) << 6;
    let constructed = if header.is_constructed() { 0x20 } else { 0 };
    Some(class | constructed | tag)
}

/// A value whose identifier is `id` as text (`Some(Some(_))`), a value Java prints as hex
/// (`Some(None)`: every type but the primitive universal strings below), or a string that does
/// not decode (`None`).
fn text(id: u8, data: &[u8]) -> Option<Option<String>> {
    // ALLOC: one value, at most the certificate's subject value.
    Some(Some(match id {
        // UTF8String.
        12 => std::str::from_utf8(data).ok()?.to_owned(),
        // PrintableString, IA5String, GeneralString: ASCII only.
        19 | 22 | 27 => {
            if !data.is_ascii() {
                return None;
            }
            // ALLOC: one value, at most the certificate's subject value.
            std::str::from_utf8(data).ok()?.to_owned()
        }
        // TeletexString, read as Latin-1 as Java reads it.
        // ALLOC: one value, at most twice the certificate's subject value.
        20 => data.iter().map(|&b| char::from(b)).collect(),
        // BMPString.
        30 => {
            if !data.len().is_multiple_of(2) {
                return None;
            }
            let units = data
                .chunks_exact(2)
                .map(|p| u16::from_be_bytes([p[0], p[1]]));
            char::decode_utf16(units)
                .collect::<Result<String, _>>()
                .ok()?
        }
        _ => return Some(None),
    }))
}

/// `#` and the lowercase hex of the value's DER encoding, `tag` its identifier byte.
fn hex(tag: u8, data: &[u8], out: &mut String) -> Option<()> {
    if data.len() > MAX_DN_BYTES {
        return None;
    }
    out.push('#');
    let mut head = [0u8; 4];
    let head = match data.len() {
        n @ 0..=127 => {
            head[..2].copy_from_slice(&[tag, u8::try_from(n).ok()?]);
            &head[..2]
        }
        n @ 128..=255 => {
            head[..3].copy_from_slice(&[tag, 0x81, u8::try_from(n).ok()?]);
            &head[..3]
        }
        n => {
            let [hi, lo] = u16::try_from(n).ok()?.to_be_bytes();
            head.copy_from_slice(&[tag, 0x82, hi, lo]);
            &head[..]
        }
    };
    for b in head.iter().chain(data) {
        write!(out, "{b:02x}").ok()?;
    }
    Some(())
}

/// Appends `value` with Java's RFC 2253 escapes: `\` before each of `,=+<>#;"\`, NUL as
/// `\00`, and `\` before each space or carriage return of a leading or trailing run.
pub(crate) fn escape(value: &str, out: &mut String) {
    let edge = |c: char| c == ' ' || c == '\r';
    let total = value.chars().count();
    let trail_from = total.saturating_sub(value.chars().rev().take_while(|c| edge(*c)).count());
    let mut in_lead = true;
    for (i, c) in value.chars().enumerate() {
        in_lead = in_lead && edge(c);
        match c {
            ',' | '=' | '+' | '<' | '>' | '#' | ';' | '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\0' => out.push_str("\\00"),
            c if edge(c) && (in_lead || i >= trail_from) => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
}

#[cfg(test)]
#[path = "subject_dn_tests.rs"]
mod tests;
