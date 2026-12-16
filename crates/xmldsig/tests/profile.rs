#![allow(missing_docs)]
//! The edges of the profile: each layout, method and key the verifier refuses, beside the
//! JDK-signed response that verifies untouched.

use std::path::Path;

use oss_xmldsig::{
    Algorithm, DSIG_NS, Document, Error, Limits, PublicKey, exclusive, verify_enveloped,
};

#[allow(clippy::disallowed_methods)]
fn bytes(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join(name),
    )
    .expect("fixture")
}

fn signed() -> String {
    String::from_utf8(bytes("saml/rsa-assertion.xml")).expect("utf-8")
}

fn check(xml: &str) -> Result<usize, Error> {
    let doc = Document::parse(xml.as_bytes(), Limits::default())?;
    let sig = doc
        .elements()
        .find(|e| doc.is(*e, DSIG_NS, "Signature"))
        .ok_or(Error::Refused("no signature"))?;
    let key = PublicKey::from_certificate(&bytes("rsa.der"))?;
    verify_enveloped(&doc, sig, &[key])
}

fn edit(from: &str, to: &str) -> String {
    let s = signed();
    assert!(s.contains(from), "{from}");
    s.replacen(from, to, 1)
}

#[test]
fn layouts_outside_the_profile_are_refused() {
    let digest_method = "<ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/>";
    let enveloped =
        "<ds:Transform Algorithm=\"http://www.w3.org/2000/09/xmldsig#enveloped-signature\"/>";
    let cases = [
        (
            edit("<ds:SignedInfo>", "<ds:SignedInfo>text"),
            "text inside a signature element",
        ),
        (
            edit("<ds:SignatureValue>", "<ds:Object/><ds:SignatureValue>"),
            "an unexpected signature layout",
        ),
        (
            edit("<ds:KeyInfo>", "<ds:Foo>").replacen("</ds:KeyInfo>", "</ds:Foo>", 1),
            "an unexpected signature element",
        ),
        (
            edit(
                "<ds:CanonicalizationMethod Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"/>",
                "<ds:CanonicalizationMethod Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"><x/></ds:CanonicalizationMethod>",
            ),
            "an unexpected canonicalisation parameter",
        ),
        (
            edit(
                "<ds:SignatureMethod Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#rsa-sha256\"/>",
                "<ds:SignatureMethod Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#rsa-sha256\"><ds:HMACOutputLength>8</ds:HMACOutputLength></ds:SignatureMethod>",
            ),
            "a signature method parameter",
        ),
        (
            edit(digest_method, ""),
            "a Reference must hold Transforms, DigestMethod and DigestValue",
        ),
        (
            edit(
                digest_method,
                "<ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"><x/></ds:DigestMethod>",
            ),
            "a digest method parameter",
        ),
        (
            edit(
                enveloped,
                "<ds:Transform Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"/>",
            ),
            "the first transform must be enveloped-signature",
        ),
        (
            edit("</ds:Transforms>", "</ds:Transforms>").replacen(
                "<ds:Transform Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\">",
                &format!("{enveloped}<!-- -->")
                    .replace("<!-- -->", "<ds:Transform Algorithm=\"urn:x\">"),
                1,
            ),
            "exactly the enveloped and exclusive transforms",
        ),
        (
            edit(
                " Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#rsa-sha256\"",
                "",
            ),
            "a missing Algorithm",
        ),
        (edit("URI=\"#_assert1\"", ""), "a Reference without a URI"),
        (
            edit("<ds:DigestValue>", "<ds:DigestValue><b/>"),
            "a value with markup",
        ),
        (edit("<ds:DigestValue>", "<ds:DigestValue>!!"), "bad base64"),
    ];
    for (xml, why) in cases {
        assert_eq!(check(&xml), Err(Error::Refused(why)), "{why}");
    }
    assert!(check(&signed()).is_ok());
}

#[test]
fn a_second_transform_other_than_exclusive_is_refused() {
    let xml = edit(
        "<ds:Transform Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\">",
        "<ds:Transform Algorithm=\"http://www.w3.org/TR/2001/REC-xml-c14n-20010315\">",
    );
    assert_eq!(
        check(&xml),
        Err(Error::Refused(
            "the second transform must be exclusive canonicalisation"
        ))
    );
}

#[test]
fn a_signature_at_the_root_or_on_an_element_without_an_id_is_refused() {
    let s = signed();
    let (start, end) = (
        s.find("<ds:Signature").expect("sig"),
        s.find("</ds:Signature>").expect("end") + 15,
    );
    let sig = s[start..end].to_owned();
    assert_eq!(check(&sig), Err(Error::Refused("a signature at the root")));
    assert_eq!(
        check(&edit(" ID=\"_assert1\"", "")),
        Err(Error::Refused("a signed element without an ID"))
    );
}

#[test]
fn keys_are_taken_only_from_rsa_and_the_two_curves() {
    assert!(matches!(
        PublicKey::from_certificate(&bytes("keys-p384.der")),
        Ok(PublicKey::P384(_))
    ));
    assert_eq!(
        PublicKey::from_certificate(&bytes("keys-p521.der")),
        Err(Error::Key("an EC curve other than P-256 or P-384"))
    );
    assert_eq!(
        PublicKey::from_certificate(&bytes("keys-ed.der")),
        Err(Error::Key("a key that is neither RSA nor EC"))
    );
    assert_eq!(
        PublicKey::from_certificate(b"junk"),
        Err(Error::Key("a certificate that does not parse"))
    );
    let rsa = PublicKey::from_certificate(&bytes("rsa.der")).expect("rsa");
    let p384 = PublicKey::from_certificate(&bytes("keys-p384.der")).expect("p384");
    for alg in [
        Algorithm::RsaSha256,
        Algorithm::RsaSha512,
        Algorithm::EcdsaSha256,
        Algorithm::EcdsaSha384,
    ] {
        assert!(!rsa.verify(alg, b"m", b"s"));
        assert!(!p384.verify(alg, b"m", b"s"));
    }
    assert_eq!(
        Algorithm::from_uri("http://www.w3.org/2001/04/xmldsig-more#rsa-sha512"),
        Ok(Algorithm::RsaSha512)
    );
    assert_eq!(
        Algorithm::from_uri("http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha384"),
        Ok(Algorithm::EcdsaSha384)
    );
}

#[test]
fn errors_print_their_kind_and_text_nodes_are_not_canonicalised() {
    for (e, text) in [
        (Error::Syntax("x"), "malformed XML: x"),
        (Error::Refused("x"), "refused: x"),
        (Error::Limit("x"), "too large: x"),
        (Error::Key("x"), "unusable key: x"),
        (Error::Invalid("x"), "invalid signature: x"),
    ] {
        assert_eq!(e.to_string(), text);
    }
    let doc = Document::parse(b"<r>t<e/></r>", Limits::default()).expect("parses");
    assert_eq!(doc.len(), 3);
    assert!(!doc.is_empty());
    assert_eq!(
        doc.text(0),
        None,
        "an element with a child element has no text"
    );
    assert!(!doc.only_elements(0));
    let text = doc.element(0).expect("root").children[0];
    assert_eq!(
        exclusive(&doc, text, None, &[], &mut Vec::new()),
        Err(Error::Refused("canonicalising a text node"))
    );
}
