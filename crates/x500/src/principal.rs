//! A certificate's subject as the security plugin's `DefaultPrincipalExtractor` prints it:
//! `X500Principal.toString()`, re-parsed by `LdapName`, joined from each `Rdn.toString()`
//! with `,`. That is the string `plugins.security.nodes_dn` is matched against, and it is not
//! `getName()` (see [`crate::rfc2253`]): keywords differ (`EMAILADDRESS`, `SERIALNUMBER`,
//! `OID.1.2.3.4`), the values of one RDN are sorted, and a trailing space is dropped where
//! Java's own quoting and re-parsing lose it. Recorded Java output pins every rule
//! (`fixtures/x500-names/principal.tsv`).

use std::cmp::Ordering;
use std::fmt::Write as _;

use x509_parser::prelude::{FromDer, X509Certificate, X509Name};

use crate::rfc2253::identifier;

/// The longest principal printed, in bytes; a longer one is no node's name.
pub const MAX_PRINCIPAL_BYTES: usize = 4096;

/// The keyword `X500Principal.toString()` gives an attribute type; every other type is
/// `OID.` and its dotted form.
fn keyword(oid: &str) -> Option<&'static str> {
    Some(match oid {
        "2.5.4.3" => "CN",
        "2.5.4.6" => "C",
        "2.5.4.7" => "L",
        "2.5.4.8" => "ST",
        "2.5.4.10" => "O",
        "2.5.4.11" => "OU",
        "2.5.4.12" => "T",
        "1.3.6.1.4.1.42.2.11.2.1" => "IP",
        "2.5.4.9" => "STREET",
        "0.9.2342.19200300.100.1.25" => "DC",
        "2.5.4.46" => "DNQ",
        "2.5.4.4" => "SURNAME",
        "2.5.4.42" => "GIVENNAME",
        "2.5.4.43" => "INITIALS",
        "2.5.4.44" => "GENERATION",
        "1.2.840.113549.1.9.1" => "EMAILADDRESS",
        "0.9.2342.19200300.100.1.1" => "UID",
        "2.5.4.5" => "SERIALNUMBER",
        _ => return None,
    })
}

/// The principal of the certificate `der`, or nothing when it is not a certificate or its
/// subject prints as no principal (see [`print()`]).
pub fn of_certificate(der: &[u8]) -> Option<String> {
    let (_, cert) = X509Certificate::from_der(der).ok()?;
    print(cert.subject())
}

/// One attribute of an RDN: its type as printed and its value as `LdapName` holds it.
struct Entry {
    kind: String,
    value: Value,
}

enum Value {
    Text(String),
    /// The value's whole DER encoding, printed as `#` and hex.
    Der(String),
}

/// `name` printed as the plugin prints a principal: RDNs last first, `,` between them, the
/// values of one RDN sorted as `Rdn` sorts them and joined with `+`; empty for an empty
/// name, as Java prints it. Nothing when Java would fail on the name or print it differently
/// (a value that does not decode in its string type, a value of exactly `""`), a value's tag
/// is not one a subject uses, or the result is over [`MAX_PRINCIPAL_BYTES`]: such a peer is no
/// node.
pub fn print(name: &X509Name<'_>) -> Option<String> {
    // ALLOC: one entry per RDN of the subject, read once per channel.
    let rdns: Vec<_> = name.iter().collect();
    if rdns.is_empty() {
        return Some(String::new());
    }
    // ALLOC: one principal per channel, at most MAX_PRINCIPAL_BYTES plus one value.
    let mut out = String::with_capacity(128);
    for (i, rdn) in rdns.iter().rev().enumerate() {
        // ALLOC: the attributes of one RDN, almost always one.
        let mut entries = Vec::with_capacity(1);
        for atv in rdn.iter() {
            let oid = atv.attr_type().to_id_string();
            let kind = match keyword(&oid) {
                Some(word) => word.to_owned(),
                // ALLOC: one attribute type name.
                None => format!("OID.{oid}"),
            };
            let value = atv.attr_value();
            let id = identifier(&value.header)?;
            let value = match text(id, value.data).ok()? {
                Some(s) => Value::Text(reparsed(&s)?),
                None => Value::Der(hex(id, value.data)?),
            };
            entries.push(Entry { kind, value });
        }
        entries.sort_by(order);
        if i > 0 {
            out.push(',');
        }
        for (j, entry) in entries.iter().enumerate() {
            if j > 0 {
                out.push('+');
            }
            out.push_str(&entry.kind);
            out.push('=');
            match &entry.value {
                Value::Text(s) => escape(s, &mut out),
                Value::Der(h) => out.push_str(h),
            }
        }
        if out.len() > MAX_PRINCIPAL_BYTES {
            return None;
        }
    }
    Some(out)
}

/// `Rdn`'s order: type ignoring case, then the value upper-cased (a DER value as its `#`
/// hex), compared by UTF-16 unit as Java's `String.compareTo` compares.
fn order(a: &Entry, b: &Entry) -> Ordering {
    let ignore_case = |s: &str| {
        s.chars()
            .flat_map(char::to_uppercase)
            .flat_map(char::to_lowercase)
            // ALLOC: one type name, only when an RDN holds more than one value.
            .collect::<String>()
    };
    ignore_case(&a.kind)
        .cmp(&ignore_case(&b.kind))
        .then_with(|| comparable(&a.value).cmp(&comparable(&b.value)))
}

fn comparable(value: &Value) -> Vec<u16> {
    match value {
        // ALLOC: one value, only when an RDN holds more than one.
        Value::Text(s) => s.to_uppercase().encode_utf16().collect(),
        // ALLOC: one value, only when an RDN holds more than one.
        Value::Der(h) => h.encode_utf16().collect(),
    }
}

/// A value of identifier `id` as text, decoded as Java's `DerValue.getAsString` decodes it:
/// `Ok(None)` for every type Java prints as hex, and `Err` for bytes that do not decode,
/// where Java's decoders put replacement characters whose count differs from Rust's: such a
/// name is no node's.
fn text(id: u8, data: &[u8]) -> Result<Option<String>, ()> {
    // ALLOC: one value, at most a few times the certificate's subject value.
    Ok(Some(match id {
        // UTF8String.
        12 => std::str::from_utf8(data).map_err(|_| ())?.to_owned(),
        // PrintableString, IA5String, GeneralString: US-ASCII.
        19 | 22 | 27 => {
            if !data.is_ascii() {
                return Err(());
            }
            data.iter().map(|&b| char::from(b)).collect()
        }
        // TeletexString: Latin-1.
        20 => data.iter().map(|&b| char::from(b)).collect(),
        // UniversalString: UTF-32.
        28 => {
            if !data.len().is_multiple_of(4) {
                return Err(());
            }
            data.as_chunks::<4>()
                .0
                .iter()
                .map(|q| char::from_u32(u32::from_be_bytes(*q)).ok_or(()))
                .collect::<Result<String, ()>>()?
        }
        // BMPString: UTF-16.
        30 => {
            if !data.len().is_multiple_of(2) {
                return Err(());
            }
            let units = data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_be_bytes(*p));
            char::decode_utf16(units)
                .collect::<Result<String, _>>()
                .map_err(|_| ())?
        }
        _ => return Ok(None),
    }))
}

/// The characters Java's `AVA.toString` quotes a value for.
const QUOTED_FOR: &str = ",+=\n<>#;\\\"";

/// The value `LdapName` holds after reading back what `X500Principal.toString()` printed
/// for `value`: Java quotes a value holding a special character, a leading or trailing space
/// or two spaces in a row, and `Rdn.unescapeValue` then drops one trailing space or carriage
/// return of a quoted value; an unquoted one loses its leading and trailing spaces and
/// carriage returns. A value already wrapped in quotes is printed as it is and read back
/// without them. Nothing for a value Java fails to read back (`""`).
fn reparsed(value: &str) -> Option<String> {
    let white = |c: char| c == ' ' || c == '\r';
    let chars: Vec<char> = value.chars().collect();
    let already_quoted = match chars.as_slice() {
        ['"', middle @ .., '"'] => Some(middle),
        _ => None,
    };
    let quoted = already_quoted.is_some() || {
        let printed_white = |c: char| c == ' ' || c == '\n';
        chars.first().is_some_and(|c| printed_white(*c))
            || chars.last().is_some_and(|c| printed_white(*c))
            || chars.iter().any(|c| QUOTED_FOR.contains(*c))
            || chars
                .windows(2)
                .any(|w| printed_white(w[0]) && printed_white(w[1]))
    };
    if !quoted {
        // ALLOC: one value.
        return Some(value.trim_matches(white).to_owned());
    }
    let inner = already_quoted.unwrap_or(&chars);
    if inner.is_empty() {
        return None;
    }
    // ALLOC: one value.
    let mut kept: String = inner.iter().collect();
    if kept.ends_with(white) {
        kept.pop();
    }
    Some(kept)
}

/// `#` and the lowercase hex of the value's whole DER encoding, `tag` its identifier byte.
fn hex(tag: u8, data: &[u8]) -> Option<String> {
    if data.len() > MAX_PRINCIPAL_BYTES {
        return None;
    }
    let len = u16::try_from(data.len()).ok()?;
    // ALLOC: one value's hex, at most twice MAX_PRINCIPAL_BYTES plus its header.
    let mut out = String::with_capacity(data.len().saturating_mul(2).saturating_add(9));
    out.push('#');
    let [hi, lo] = len.to_be_bytes();
    let head: &[u8] = match data.len() {
        0..=127 => &[tag, lo],
        128..=255 => &[tag, 0x81, lo],
        _ => &[tag, 0x82, hi, lo],
    };
    for b in head.iter().chain(data) {
        write!(out, "{b:02x}").ok()?;
    }
    Some(out)
}

/// Appends `value` with `Rdn.escapeValue`'s escapes: `\` before each of `,=+<>#;"\`
/// anywhere, and before each space or carriage return of a leading or trailing run.
fn escape(value: &str, out: &mut String) {
    let white = |c: char| c == ' ' || c == '\r';
    let total = value.chars().count();
    let lead = value.chars().take_while(|c| white(*c)).count();
    let trail_from = total.saturating_sub(value.chars().rev().take_while(|c| white(*c)).count());
    for (i, c) in value.chars().enumerate() {
        if i < lead || i >= trail_from || ",=+<>#;\"\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
}

#[cfg(test)]
#[path = "principal_tests.rs"]
mod tests;
