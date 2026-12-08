//! Reading what a client sends: the SPNEGO or raw Kerberos GSS token around an AP-REQ, and the
//! ticket and authenticator inside it (RFC 4120, RFC 4121, RFC 4178). Only DER's definite
//! lengths are read, and anything outside the shapes below is a refusal.

use crate::security_ldap::ber::{Element, children, element};

/// SPNEGO, 1.3.6.1.5.5.2.
const SPNEGO: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x02];
/// Kerberos 5, 1.2.840.113554.1.2.2.
const KRB5: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x12, 0x01, 0x02, 0x02];
/// Kerberos 5 as Microsoft's clients name it, 1.2.840.48018.1.2.2.
const KRB5_MS: &[u8] = &[0x2a, 0x86, 0x48, 0x82, 0xf7, 0x12, 0x01, 0x02, 0x02];
/// A universal OBJECT IDENTIFIER.
const OID: u8 = 0x06;
/// A universal SEQUENCE.
const SEQUENCE: u8 = 0x30;
/// A universal GeneralString.
const GENERAL_STRING: u8 = 0x1b;
/// A universal GeneralizedTime.
const TIME: u8 = 0x18;
/// The most nested Kerberos messages a token may hold, counting the wrappers.
const MAX_ENVELOPES: usize = 4;

/// An encrypted part: its type, key version and ciphertext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed<'a> {
    /// The encryption type.
    pub etype: i32,
    /// The key version, when named.
    pub kvno: Option<u32>,
    /// The ciphertext.
    pub cipher: &'a [u8],
}

/// A principal: its name components.
pub type Name = Vec<String>;

/// The AP-REQ of a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApReq<'a> {
    /// The ticket's realm.
    pub realm: String,
    /// The ticket's server name.
    pub server: Name,
    /// The ticket's encrypted part.
    pub ticket: Sealed<'a>,
    /// The authenticator.
    pub authenticator: Sealed<'a>,
}

/// The decrypted part of a ticket that the checks read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketPart {
    /// Whether the INVALID flag is set.
    pub invalid: bool,
    /// The session key's type.
    pub key_type: i32,
    /// The session key.
    pub key: Vec<u8>,
    /// The client's realm.
    pub realm: String,
    /// The client's name.
    pub client: Name,
    /// The start time (or, without one, the authentication time), seconds since the epoch.
    pub start: i64,
    /// The end time, seconds since the epoch.
    pub end: i64,
}

/// The decrypted authenticator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authenticator {
    /// The client's realm.
    pub realm: String,
    /// The client's name.
    pub client: Name,
    /// The checksum's type and bytes, when present.
    pub checksum: Option<(i32, Vec<u8>)>,
    /// The client's time, seconds since the epoch.
    pub time: i64,
}

/// The AP-REQ a header's decoded token carries, or `None`.
#[must_use]
pub fn ap_req(token: &[u8]) -> Option<ApReq<'_>> {
    let mut inner = token;
    for _ in 0..MAX_ENVELOPES {
        let outer = whole(inner, 0x60)?;
        let oid = element(outer.body)?;
        if oid.tag != OID {
            return None;
        }
        if oid.body == SPNEGO {
            inner = mech_token(oid.rest)?;
        } else if oid.body == KRB5 || oid.body == KRB5_MS {
            let msg = oid.rest.strip_prefix(&[0x01, 0x00])?;
            return parse_ap_req(msg);
        } else {
            return None;
        }
    }
    None
}

/// The element at the start of `bytes` with tag `tag` and nothing after it.
fn whole(bytes: &[u8], tag: u8) -> Option<Element<'_>> {
    let e = element(bytes)?;
    (e.tag == tag && e.rest.is_empty()).then_some(e)
}

/// A NegTokenInit's optimistic mechanism token, taken only when its first mechanism is Kerberos.
fn mech_token(body: &[u8]) -> Option<&[u8]> {
    let init = whole(body, 0xa0)?;
    let fields = children(whole(init.body, SEQUENCE)?.body)?;
    let mechs = field(&fields, 0)?;
    let first = element(whole(mechs, SEQUENCE)?.body)?;
    if first.tag != OID || !(first.body == KRB5 || first.body == KRB5_MS) {
        return None;
    }
    Some(whole(field(&fields, 2)?, 0x04)?.body)
}

/// The body of context field `[n]` of a constructed SEQUENCE's children.
fn field<'a>(fields: &[Element<'a>], n: u8) -> Option<&'a [u8]> {
    fields.iter().find(|f| f.tag == 0xa0 | n).map(|f| f.body)
}

/// The children of `[APPLICATION n] SEQUENCE`.
fn application(bytes: &[u8], n: u8) -> Option<Vec<Element<'_>>> {
    let app = whole(bytes, 0x60 | n)?;
    children(whole(app.body, SEQUENCE)?.body)
}

fn int(body: &[u8]) -> Option<i64> {
    let e = whole(body, 0x02)?;
    if e.body.is_empty() || e.body.len() > 8 {
        return None;
    }
    let negative = e.body.first().is_some_and(|b| *b >= 0x80);
    let start: i64 = if negative { -1 } else { 0 };
    e.body.iter().try_fold(start, |acc, b| {
        acc.checked_shl(8).map(|v| v | i64::from(*b))
    })
}

fn int32(body: &[u8]) -> Option<i32> {
    i32::try_from(int(body)?).ok()
}

fn text(body: &[u8]) -> Option<String> {
    let e = whole(body, GENERAL_STRING)?;
    // ALLOC: one name component, bounded by the 64 KiB token.
    String::from_utf8(e.body.to_vec()).ok()
}

fn octets(body: &[u8]) -> Option<&[u8]> {
    Some(whole(body, 0x04)?.body)
}

fn name(body: &[u8]) -> Option<Name> {
    let fields = children(whole(body, SEQUENCE)?.body)?;
    let parts = children(whole(field(&fields, 1)?, SEQUENCE)?.body)?;
    if parts.is_empty() {
        return None;
    }
    parts
        .iter()
        .map(|p| {
            if p.tag != GENERAL_STRING {
                return None;
            }
            // ALLOC: one name component, bounded by the 64 KiB token.
            String::from_utf8(p.body.to_vec()).ok()
        })
        .collect()
}

fn sealed(body: &[u8]) -> Option<Sealed<'_>> {
    let fields = children(whole(body, SEQUENCE)?.body)?;
    let kvno = match field(&fields, 1) {
        Some(k) => Some(u32::try_from(int(k)?).ok()?),
        None => None,
    };
    Some(Sealed {
        etype: int32(field(&fields, 0)?)?,
        kvno,
        cipher: octets(field(&fields, 2)?)?,
    })
}

fn parse_ap_req(msg: &[u8]) -> Option<ApReq<'_>> {
    let fields = application(msg, 14)?;
    if int(field(&fields, 0)?)? != 5 || int(field(&fields, 1)?)? != 14 {
        return None;
    }
    let ticket = application(field(&fields, 3)?, 1)?;
    if int(field(&ticket, 0)?)? != 5 {
        return None;
    }
    Some(ApReq {
        realm: text(field(&ticket, 1)?)?,
        server: name(field(&ticket, 2)?)?,
        ticket: sealed(field(&ticket, 3)?)?,
        authenticator: sealed(field(&fields, 4)?)?,
    })
}

/// Seconds since the epoch of a KerberosTime, `YYYYMMDDHHMMSSZ`.
fn time(body: &[u8]) -> Option<i64> {
    let e = whole(body, TIME)?;
    let t = e.body;
    if t.len() != 15 || t.last() != Some(&b'Z') {
        return None;
    }
    let num = |from: usize, len: usize| -> Option<i64> {
        let digits = t.get(from..from.checked_add(len)?)?;
        digits.iter().try_fold(0i64, |acc, d| {
            d.is_ascii_digit().then(|| {
                acc.checked_mul(10)?
                    .checked_add(i64::from(d.wrapping_sub(b'0')))
            })?
        })
    };
    let (y, mo, d) = (num(0, 4)?, num(4, 2)?, num(6, 2)?);
    let (h, mi, s) = (num(8, 2)?, num(10, 2)?, num(12, 2)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let days = days_from_civil(y, mo, d)?;
    days.checked_mul(86_400)?
        .checked_add(h.checked_mul(3600)?)?
        .checked_add(mi.checked_mul(60)?)?
        .checked_add(s)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
// ARITH: the year has four digits, so every term is far below i64's range.
#[allow(clippy::arithmetic_side_effects)]
fn days_from_civil(y: i64, m: i64, d: i64) -> Option<i64> {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// The fields of a decrypted ticket part.
#[must_use]
pub fn ticket_part(plain: &[u8]) -> Option<TicketPart> {
    let fields = application(plain, 3)?;
    let flags = whole(field(&fields, 0)?, 0x03)?.body;
    // INVALID is bit 7: the last bit of the first byte after the unused-bit count.
    let invalid = flags.get(1).is_some_and(|b| b & 0x01 != 0);
    let key = children(whole(field(&fields, 1)?, SEQUENCE)?.body)?;
    let auth = time(field(&fields, 5)?)?;
    let start = match field(&fields, 6) {
        Some(t) => time(t)?,
        None => auth,
    };
    Some(TicketPart {
        invalid,
        key_type: int32(field(&key, 0)?)?,
        // ALLOC: one session key of 16 or 32 bytes.
        key: octets(field(&key, 1)?)?.to_vec(),
        realm: text(field(&fields, 2)?)?,
        client: name(field(&fields, 3)?)?,
        start,
        end: time(field(&fields, 7)?)?,
    })
}

/// The fields of a decrypted authenticator.
#[must_use]
pub fn authenticator(plain: &[u8]) -> Option<Authenticator> {
    let fields = application(plain, 2)?;
    if int(field(&fields, 0)?)? != 5 {
        return None;
    }
    let checksum = match field(&fields, 3) {
        Some(c) => {
            let c = children(whole(c, SEQUENCE)?.body)?;
            // ALLOC: one GSS checksum, at most the 64 KiB token.
            Some((int32(field(&c, 0)?)?, octets(field(&c, 1)?)?.to_vec()))
        }
        None => None,
    };
    Some(Authenticator {
        realm: text(field(&fields, 1)?)?,
        client: name(field(&fields, 2)?)?,
        checksum,
        time: time(field(&fields, 5)?)?,
    })
}

#[cfg(test)]
#[path = "token_tests.rs"]
mod tests;
