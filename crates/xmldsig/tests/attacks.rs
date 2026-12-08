#![allow(missing_docs)]
//! Planted attacks on a JDK-signed response: each must be refused, and the untouched response
//! must verify, so a refusal is the attack's doing.

use std::path::Path;

use oss_xmldsig::{DSIG_NS, Document, Error, Limits, PublicKey, verify_enveloped};

// The fixtures are small files of this crate, read whole by the test only.
#[allow(clippy::disallowed_methods)]
fn fixture(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name);
    String::from_utf8(std::fs::read(&p).expect("fixture")).expect("utf-8")
}

#[allow(clippy::disallowed_methods)]
fn rsa() -> PublicKey {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/rsa.der");
    PublicKey::from_certificate(&std::fs::read(p).expect("cert")).expect("key")
}

/// Verifies the first signature of `xml`, returning the signed element's ID.
fn check(xml: &str) -> Result<String, Error> {
    let doc = Document::parse(xml.as_bytes(), Limits::default())?;
    let sig = doc
        .elements()
        .find(|e| doc.is(*e, DSIG_NS, "Signature"))
        .ok_or(Error::Refused("no signature"))?;
    let signed = verify_enveloped(&doc, sig, &[rsa()])?;
    Ok(doc.attr(signed, "ID").unwrap_or_default().to_owned())
}

fn signed() -> String {
    fixture("saml/rsa-assertion.xml")
}

fn edit(from: &str, to: &str) -> String {
    let s = signed();
    assert!(s.contains(from), "{from}");
    s.replacen(from, to, 1)
}

#[test]
fn the_untouched_response_verifies() {
    assert_eq!(check(&signed()).as_deref(), Ok("_assert1"));
}

#[test]
fn a_changed_value_breaks_the_digest() {
    let e = check(&edit("alice@example.com", "admin@example.com"));
    assert_eq!(e, Err(Error::Invalid("the digest differs")));
}

#[test]
fn a_comment_in_the_name_id_is_refused_before_anything() {
    let e = check(&edit(
        "alice@example.com",
        "alice@example.com<!---->.evil.com",
    ));
    assert_eq!(e, Err(Error::Refused("a comment")));
}

#[test]
fn a_changed_signature_value_does_not_verify() {
    let s = signed();
    let at = s.find("<ds:SignatureValue>").expect("value") + "<ds:SignatureValue>".len();
    let flipped = if &s[at..=at] == "A" { "B" } else { "A" };
    let forged = format!("{}{}{}", &s[..at], flipped, &s[at + 1..]);
    assert_eq!(
        check(&forged),
        Err(Error::Invalid("no key verifies the signature"))
    );
}

#[test]
fn a_duplicate_id_is_refused() {
    let e = check(&edit("<saml:Subject>", "<saml:Subject ID=\"_assert1\">"));
    assert_eq!(e, Err(Error::Refused("a duplicate ID")));
}

#[test]
fn a_reference_to_another_element_is_refused() {
    let e = check(&edit("URI=\"#_assert1\"", "URI=\"#_resp1\""));
    assert_eq!(e, Err(Error::Refused("a Reference to another element")));
    let e = check(&edit("URI=\"#_assert1\"", "URI=\"\""));
    assert_eq!(e, Err(Error::Refused("a Reference to another element")));
}

#[test]
fn a_moved_signature_signs_nothing_it_is_found_in() {
    // The signature, cut out of the assertion and pasted into the response, names an element
    // that is not its parent.
    let s = signed();
    let (start, end) = (
        s.find("<ds:Signature").expect("sig"),
        s.find("</ds:Signature>").expect("end") + 15,
    );
    let sig = &s[start..end];
    let without = format!("{}{}", &s[..start], &s[end..]);
    let moved = without.replacen("<samlp:Status>", &format!("{sig}<samlp:Status>"), 1);
    assert_eq!(
        check(&moved),
        Err(Error::Refused("a Reference to another element"))
    );
}

#[test]
fn methods_outside_the_profile_are_refused() {
    for (from, to, why) in [
        (
            "xmldsig-more#rsa-sha256",
            "xmldsig#hmac-sha1",
            "a signature method outside the profile",
        ),
        (
            "xmldsig-more#rsa-sha256",
            "xmldsig#rsa-sha1",
            "a signature method outside the profile",
        ),
        (
            "xmlenc#sha256",
            "xmldsig#sha1",
            "a digest other than SHA-256 or SHA-512",
        ),
    ] {
        assert_eq!(check(&edit(from, to)), Err(Error::Refused(why)), "{to}");
    }
    let with_comments = edit(
        "<ds:CanonicalizationMethod Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"/>",
        "<ds:CanonicalizationMethod Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#WithComments\"/>",
    );
    assert_eq!(
        check(&with_comments),
        Err(Error::Refused(
            "a canonicalisation other than exclusive without comments"
        ))
    );
}

#[test]
fn an_extra_reference_or_transform_is_refused() {
    let s = signed();
    let (start, end) = (
        s.find("<ds:Reference").expect("ref"),
        s.find("</ds:Reference>").expect("end") + 15,
    );
    let twice = format!("{}{}{}", &s[..end], &s[start..end], &s[end..]);
    assert_eq!(
        check(&twice),
        Err(Error::Refused("SignedInfo must hold one Reference"))
    );
    let xpath = edit(
        "<ds:Transforms>",
        "<ds:Transforms><ds:Transform Algorithm=\"http://www.w3.org/TR/1999/REC-xpath-19991116\"/>",
    );
    assert_eq!(
        check(&xpath),
        Err(Error::Refused(
            "exactly the enveloped and exclusive transforms"
        ))
    );
}

#[test]
fn an_entity_expansion_never_parses() {
    let bomb = format!("<!DOCTYPE r [<!ENTITY a \"aaaa\">]>{}", signed());
    assert_eq!(
        check(&bomb),
        Err(Error::Refused("a document type declaration"))
    );
}

#[test]
fn key_info_never_picks_the_key() {
    // A certificate the attacker controls in KeyInfo changes nothing: only the caller's keys
    // count, so the response still verifies with the IdP's key and the swap is harmless.
    let s = signed();
    let (a, b) = (
        s.find("<ds:X509Certificate>").expect("cert") + 20,
        s.find("</ds:X509Certificate>").expect("end"),
    );
    let swapped = format!("{}{}{}", &s[..a], "MIIB", &s[b..]);
    assert_eq!(check(&swapped).as_deref(), Ok("_assert1"));
}
