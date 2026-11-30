//! Reading a JSON Web Key Set into the keys a token may be checked with
//! ([ADR 0093](../../../docs/adr/0093-oidc-keys-come-from-a-background-fetch-never-the-request-path.md)).
//!
//! Only keys that can sign count: `use` absent or `sig`, RSA of 2048 bits or
//! more, and P-256 or P-384. A shared secret (`oct`) is never taken from a
//! published set.

use oss_doc::mapping::json::{Json, parse};

use crate::security_jwt::{Key, decode};

/// The most keys kept from one set.
pub const MAX_KEYS: usize = 32;

/// One key and the `kid` that names it, if it has one.
pub type Keyed = (Option<String>, Key);

/// A DER length.
// ARITH: `len` is at most the key's size, so the byte counts are small.
#[allow(clippy::arithmetic_side_effects)]
fn der_len(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(u8::try_from(len).unwrap_or(0));
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        out.push(0x80 | u8::try_from(bytes.len() - skip).unwrap_or(0));
        out.extend_from_slice(&bytes[skip..]);
    }
}

/// A DER INTEGER holding the unsigned big-endian `value`.
fn der_uint(value: &[u8], out: &mut Vec<u8>) {
    let skip = value.iter().take_while(|b| **b == 0).count();
    let value = &value[skip..];
    out.push(0x02);
    let pad = value.first().is_some_and(|b| *b >= 0x80);
    der_len(value.len().saturating_add(usize::from(pad)), out);
    if pad {
        out.push(0);
    }
    out.extend_from_slice(value);
}

fn text<'a>(jwk: &'a Json, key: &str) -> Option<&'a str> {
    match jwk.get(key) {
        Some(Json::Str(s)) => Some(s),
        _ => None,
    }
}

/// The significant bytes of an RSA modulus.
fn significant(n: &[u8]) -> usize {
    n.len()
        .saturating_sub(n.iter().take_while(|b| **b == 0).count())
}

fn rsa(jwk: &Json) -> Option<Key> {
    let n = decode(text(jwk, "n")?.as_bytes())?;
    let e = decode(text(jwk, "e")?.as_bytes())?;
    if !(256..=1024).contains(&significant(&n)) || e.is_empty() || e.len() > 8 {
        return None;
    }
    // ALLOC: one key, at most 1 KiB of modulus (8192 bits).
    let mut body = Vec::with_capacity(n.len().saturating_add(16));
    der_uint(&n, &mut body);
    der_uint(&e, &mut body);
    let mut out = vec![0x30];
    der_len(body.len(), &mut out);
    out.extend_from_slice(&body);
    Some(Key::Rsa(out))
}

fn ec(jwk: &Json) -> Option<Key> {
    let (curve, size) = match text(jwk, "crv")? {
        "P-256" => (true, 32),
        "P-384" => (false, 48),
        _ => return None,
    };
    let x = decode(text(jwk, "x")?.as_bytes())?;
    let y = decode(text(jwk, "y")?.as_bytes())?;
    if x.len() != size || y.len() != size {
        return None;
    }
    // ALLOC: one key point.
    let mut point = vec![4];
    point.extend_from_slice(&x);
    point.extend_from_slice(&y);
    Some(if curve {
        Key::P256(point)
    } else {
        Key::P384(point)
    })
}

/// The signing keys of the key set `body`, in order, at most [`MAX_KEYS`].
/// A key that cannot sign, or that is malformed, is skipped.
#[must_use]
pub fn keys(body: &[u8]) -> Vec<Keyed> {
    let Ok(doc) = parse(body) else {
        return Vec::new();
    };
    let Some(Json::Arr(list)) = doc.get("keys") else {
        return Vec::new();
    };
    list.iter()
        .filter(|jwk| match jwk.get("use") {
            None => true,
            Some(Json::Str(u)) => u == "sig",
            Some(_) => false,
        })
        .filter_map(|jwk| {
            let key = match text(jwk, "kty")? {
                "RSA" => rsa(jwk)?,
                "EC" => ec(jwk)?,
                _ => return None,
            };
            Some((text(jwk, "kid").map(str::to_owned), key))
        })
        .take(MAX_KEYS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../fixtures/security-oidc/oidc.json");

    fn jwks(name: &str) -> Vec<u8> {
        let v: serde_json::Value = serde_json::from_str(FIXTURE).expect("fixture");
        v[name].to_string().into_bytes()
    }

    // docs/specs/security-complete AC-29
    #[test]
    fn only_keys_that_can_sign_are_taken() {
        let got = keys(&jwks("jwks_initial"));
        let kids: Vec<_> = got.iter().map(|(k, _)| k.as_deref()).collect();
        // The oct key, the 1024-bit RSA key and the use=enc key are skipped.
        assert_eq!(kids, [Some("rsa-1"), Some("ec-1")]);
        assert!(matches!(got[0].1, Key::Rsa(_)));
        assert!(matches!(got[1].1, Key::P256(ref p) if p.len() == 65 && p[0] == 4));
    }

    // docs/specs/security-complete AC-30
    #[test]
    fn a_key_set_is_cut_at_32_keys() {
        let v: serde_json::Value = serde_json::from_str(FIXTURE).expect("fixture");
        let one = v["jwks_initial"]["keys"][0].clone();
        let many = serde_json::json!({"keys": vec![one; 40]});
        assert_eq!(keys(many.to_string().as_bytes()).len(), MAX_KEYS);
    }

    #[test]
    fn a_malformed_set_holds_no_key() {
        for bad in [
            "",
            "[]",
            r#"{"keys":5}"#,
            r#"{"keys":[{"kty":"RSA"}]}"#,
            r#"{"keys":[{"kty":"EC","crv":"P-521","x":"AA","y":"AA"}]}"#,
            r#"{"keys":[{"kty":"EC","crv":"P-256","x":"AA","y":"AA"}]}"#,
            r#"{"keys":[{"kty":"RSA","n":"AQAB","e":"AQAB"}]}"#,
            r#"{"keys":[{"kty":"RSA","n":"AQAB","e":"AQAB","use":5}]}"#,
            &format!(
                r#"{{"keys":[{{"kty":"RSA","n":"{}","e":"AQAB"}}]}}"#,
                "_".repeat(1400)
            ),
        ] {
            assert!(keys(bad.as_bytes()).is_empty(), "{bad}");
        }
    }

    #[test]
    fn der_integers_are_unsigned_and_lengths_long_form() {
        let mut out = Vec::new();
        der_uint(&[0, 0, 0x80, 1], &mut out);
        assert_eq!(out, [2, 3, 0, 0x80, 1]);
        let mut out = Vec::new();
        der_len(127, &mut out);
        der_len(128, &mut out);
        der_len(300, &mut out);
        assert_eq!(out, [127, 0x81, 128, 0x82, 1, 44]);
    }
}
