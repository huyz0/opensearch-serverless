//! Enveloped XML-DSig verification for one profile: a `Signature` that is a direct child of the
//! element it signs, one `Reference` to that element's `ID`, the enveloped-signature and
//! exclusive canonicalisation transforms, SHA-256 or SHA-512 digests, and RSA or ECDSA
//! signatures checked against the caller's keys only (`KeyInfo` is ignored).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::Error;
use crate::c14n::{EXC_C14N, exclusive};
use crate::key::{Algorithm, PublicKey};
use crate::tree::Document;

/// The XML-DSig namespace.
pub const DSIG_NS: &str = "http://www.w3.org/2000/09/xmldsig#";
const ENVELOPED: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
const SHA256: &str = "http://www.w3.org/2001/04/xmlenc#sha256";
const SHA512: &str = "http://www.w3.org/2001/04/xmlenc#sha512";

/// Checks that every `ID` attribute in `doc` is unique.
///
/// # Errors
///
/// Two elements carry the same `ID`.
pub fn unique_ids(doc: &Document) -> Result<(), Error> {
    // ALLOC: one reference an element with an ID, bounded by the nodes.
    let mut ids: Vec<&str> = doc.elements().filter_map(|e| doc.attr(e, "ID")).collect();
    ids.sort_unstable();
    if ids.windows(2).any(|w| w[0] == w[1]) {
        return Err(Error::Refused("a duplicate ID"));
    }
    Ok(())
}

/// The child elements of `id`, refusing non-whitespace text between them.
fn children(doc: &Document, id: usize) -> Result<Vec<usize>, Error> {
    if !doc.only_elements(id) {
        return Err(Error::Refused("text inside a signature element"));
    }
    // ALLOC: the few children of a signature element.
    Ok(doc.child_elements(id).collect())
}

fn ds(doc: &Document, id: usize, local: &str) -> Result<(), Error> {
    if doc.is(id, DSIG_NS, local) {
        Ok(())
    } else {
        Err(Error::Refused("an unexpected signature element"))
    }
}

fn algorithm(doc: &Document, id: usize) -> Result<&str, Error> {
    doc.attr(id, "Algorithm")
        .ok_or(Error::Refused("a missing Algorithm"))
}

/// The `InclusiveNamespaces` prefixes under a canonicalisation element, `None` for `#default`.
fn inclusive(doc: &Document, method: usize) -> Result<Vec<Option<String>>, Error> {
    let kids = children(doc, method)?;
    match kids.as_slice() {
        [] => Ok(Vec::new()),
        [one]
            if doc.is(*one, EXC_C14N, "InclusiveNamespaces") && children(doc, *one)?.is_empty() =>
        {
            Ok(doc
                .attr(*one, "PrefixList")
                .unwrap_or("")
                .split_ascii_whitespace()
                // ALLOC: one prefix a listed name, bounded by the input.
                .map(|p| (p != "#default").then(|| p.to_owned()))
                .collect())
        }
        _ => Err(Error::Refused("an unexpected canonicalisation parameter")),
    }
}

fn decode(doc: &Document, id: usize) -> Result<Vec<u8>, Error> {
    let text = doc.text(id).ok_or(Error::Refused("a value with markup"))?;
    // ALLOC: the base64 text without whitespace, bounded by the input.
    let compact: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    STANDARD
        .decode(compact)
        .map_err(|_| Error::Refused("bad base64"))
}

/// Verifies the enveloped `signature` against `keys` and returns the element it signs, the
/// `Signature`'s parent.
///
/// # Errors
///
/// The signature is outside the profile, its digest differs, or no key verifies it.
pub fn verify_enveloped(
    doc: &Document,
    signature: usize,
    keys: &[PublicKey],
) -> Result<usize, Error> {
    ds(doc, signature, "Signature")?;
    let signed = doc
        .node(signature)
        .parent
        .ok_or(Error::Refused("a signature at the root"))?;
    let id = doc
        .attr(signed, "ID")
        .ok_or(Error::Refused("a signed element without an ID"))?;
    unique_ids(doc)?;
    let parts = children(doc, signature)?;
    let (signed_info, value) = match parts.as_slice() {
        [si, sv] | [si, sv, _] => (*si, *sv),
        _ => return Err(Error::Refused("an unexpected signature layout")),
    };
    ds(doc, signed_info, "SignedInfo")?;
    ds(doc, value, "SignatureValue")?;
    if let Some(info) = parts.get(2) {
        ds(doc, *info, "KeyInfo")?;
    }
    let info = children(doc, signed_info)?;
    let [c14n, method, reference] = info.as_slice() else {
        return Err(Error::Refused("SignedInfo must hold one Reference"));
    };
    ds(doc, *c14n, "CanonicalizationMethod")?;
    if algorithm(doc, *c14n)? != EXC_C14N {
        return Err(Error::Refused(
            "a canonicalisation other than exclusive without comments",
        ));
    }
    let info_prefixes = inclusive(doc, *c14n)?;
    ds(doc, *method, "SignatureMethod")?;
    if !children(doc, *method)?.is_empty() {
        return Err(Error::Refused("a signature method parameter"));
    }
    let alg = Algorithm::from_uri(algorithm(doc, *method)?)?;
    ds(doc, *reference, "Reference")?;
    let uri = doc
        .attr(*reference, "URI")
        .ok_or(Error::Refused("a Reference without a URI"))?;
    if uri.strip_prefix('#') != Some(id) {
        return Err(Error::Refused("a Reference to another element"));
    }
    let digest = reference_digest(doc, *reference, signed, signature)?;
    let digest_value = doc
        .child_elements(*reference)
        .last()
        .ok_or(Error::Refused("no digest"))?;
    ds(doc, digest_value, "DigestValue")?;
    if !constant_time_eq(&digest, &decode(doc, digest_value)?) {
        return Err(Error::Invalid("the digest differs"));
    }
    // ALLOC: SignedInfo's canonical bytes, bounded by the input.
    let mut canonical = Vec::new();
    let prefixes: Vec<Option<&str>> = info_prefixes.iter().map(Option::as_deref).collect();
    exclusive(doc, signed_info, None, &prefixes, &mut canonical)?;
    let signature_value = decode(doc, value)?;
    if keys
        .iter()
        .any(|k| k.verify(alg, &canonical, &signature_value))
    {
        Ok(signed)
    } else {
        Err(Error::Invalid("no key verifies the signature"))
    }
}

/// The digest the `Reference` names, computed over `signed` without `signature`.
fn reference_digest(
    doc: &Document,
    reference: usize,
    signed: usize,
    signature: usize,
) -> Result<Vec<u8>, Error> {
    let parts = children(doc, reference)?;
    let [transforms, method, _value] = parts.as_slice() else {
        return Err(Error::Refused(
            "a Reference must hold Transforms, DigestMethod and DigestValue",
        ));
    };
    ds(doc, *transforms, "Transforms")?;
    let list = children(doc, *transforms)?;
    let [first, second] = list.as_slice() else {
        return Err(Error::Refused(
            "exactly the enveloped and exclusive transforms",
        ));
    };
    for t in [first, second] {
        ds(doc, *t, "Transform")?;
    }
    if algorithm(doc, *first)? != ENVELOPED || !children(doc, *first)?.is_empty() {
        return Err(Error::Refused(
            "the first transform must be enveloped-signature",
        ));
    }
    if algorithm(doc, *second)? != EXC_C14N {
        return Err(Error::Refused(
            "the second transform must be exclusive canonicalisation",
        ));
    }
    let prefixes = inclusive(doc, *second)?;
    ds(doc, *method, "DigestMethod")?;
    if !children(doc, *method)?.is_empty() {
        return Err(Error::Refused("a digest method parameter"));
    }
    let digest = match algorithm(doc, *method)? {
        SHA256 => &ring::digest::SHA256,
        SHA512 => &ring::digest::SHA512,
        _ => return Err(Error::Refused("a digest other than SHA-256 or SHA-512")),
    };
    // ALLOC: the signed element's canonical bytes, bounded by the input.
    let mut canonical = Vec::new();
    let prefixes: Vec<Option<&str>> = prefixes.iter().map(Option::as_deref).collect();
    exclusive(doc, signed, Some(signature), &prefixes, &mut canonical)?;
    Ok(ring::digest::digest(digest, &canonical).as_ref().to_vec())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
