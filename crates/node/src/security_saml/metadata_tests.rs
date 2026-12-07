//! Metadata parsing: the IdP chosen by entity id, redirect bindings only, signing keys only.

use super::*;
use crate::security_saml::test_idp::{IDP, Idp as TestIdp};

const SSO: &str = "https://idp.example.com/sso";

#[test]
fn an_entity_descriptor_gives_the_urls_and_the_key() {
    let idp = TestIdp::new();
    let read = parse(
        idp.metadata(SSO, Some("https://idp.example.com/slo"))
            .as_bytes(),
        IDP,
    )
    .unwrap();
    assert_eq!(
        read,
        Idp {
            sso: SSO.to_owned(),
            slo: Some("https://idp.example.com/slo".to_owned()),
            keys: vec![idp.public()],
        }
    );
    let no_slo = parse(idp.metadata(SSO, None).as_bytes(), IDP).unwrap();
    assert_eq!(no_slo.slo, None);
}

#[test]
fn the_entity_is_chosen_by_id_in_an_aggregate() {
    let a = TestIdp::new();
    let b = TestIdp::new();
    let other = b
        .metadata("https://other/sso", None)
        .replace(IDP, "http://other")
        .replace(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- test IdP -->\n",
            "",
        );
    let mine = a.metadata(SSO, None).replace(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- test IdP -->\n",
        "",
    );
    let aggregate =
        format!("<md:EntitiesDescriptor xmlns:md=\"{MD}\">{other}{mine}</md:EntitiesDescriptor>");
    let read = parse(aggregate.as_bytes(), IDP).unwrap();
    assert_eq!(
        (read.sso.as_str(), read.keys.clone()),
        (SSO, vec![a.public()])
    );
    assert_eq!(
        parse(aggregate.as_bytes(), "http://other").unwrap().keys,
        vec![b.public()]
    );
    let err = parse(aggregate.as_bytes(), "http://missing").unwrap_err();
    assert!(err.contains("does not describe"), "{err}");
}

#[test]
fn only_signing_keys_and_redirect_bindings_count() {
    let idp = TestIdp::new();
    let xml = idp.metadata(SSO, None);
    let encryption = xml.replace("use=\"signing\"", "use=\"encryption\"");
    assert!(
        parse(encryption.as_bytes(), IDP)
            .unwrap_err()
            .contains("no usable signing")
    );
    let unmarked = xml.replace(" use=\"signing\"", "");
    assert_eq!(parse(unmarked.as_bytes(), IDP).unwrap().keys.len(), 1);
    let post_only = xml.replace(
        &format!("Binding=\"{REDIRECT}\" Location=\"{SSO}\""),
        "Binding=\"post\" Location=\"x\"",
    );
    assert!(
        parse(post_only.as_bytes(), IDP)
            .unwrap_err()
            .contains("SingleSignOnService")
    );
    let blank = xml.replace(&format!("Location=\"{SSO}\""), "Location=\" \"");
    assert!(parse(blank.as_bytes(), IDP).is_err());
    let sp = xml.replace("md:IDPSSODescriptor", "md:SPSSODescriptor");
    assert!(
        parse(sp.as_bytes(), IDP)
            .unwrap_err()
            .contains("not an identity provider")
    );
}

#[test]
fn bad_certificates_are_skipped_and_duplicates_kept_once() {
    let idp = TestIdp::new();
    let xml = idp.metadata(SSO, None);
    let cert_start = xml.find("<ds:X509Certificate>").unwrap();
    let cert_end = xml.find("</ds:X509Certificate>").unwrap() + "</ds:X509Certificate>".len();
    let cert = &xml[cert_start..cert_end];
    let doubled = xml.replacen(cert, &format!("<ds:X509Certificate>!!</ds:X509Certificate><ds:X509Certificate>AAAA</ds:X509Certificate>{cert}{cert}"), 1);
    assert_eq!(
        parse(doubled.as_bytes(), IDP).unwrap().keys,
        vec![idp.public()]
    );
    let none = xml.replacen(cert, "<ds:X509Certificate>AAAA</ds:X509Certificate>", 1);
    assert!(parse(none.as_bytes(), IDP).is_err());
}

#[test]
fn keys_are_capped_and_bad_documents_refused() {
    let idps: Vec<TestIdp> = (0..MAX_KEYS + 2).map(|_| TestIdp::new()).collect();
    let xml = idps[0].metadata(SSO, None);
    let descriptors: String = idps
        .iter()
        .map(|i| {
            let m = i.metadata(SSO, None);
            let s = m.find("<md:KeyDescriptor").unwrap();
            let e = m.find("</md:KeyDescriptor>").unwrap() + "</md:KeyDescriptor>".len();
            m[s..e].to_owned()
        })
        .collect();
    let s = xml.find("<md:KeyDescriptor").unwrap();
    let e = xml.find("</md:KeyDescriptor>").unwrap() + "</md:KeyDescriptor>".len();
    let many = format!("{}{descriptors}{}", &xml[..s], &xml[e..]);
    assert_eq!(parse(many.as_bytes(), IDP).unwrap().keys.len(), MAX_KEYS);
    assert!(
        parse(b"<md:EntityDescriptor", IDP)
            .unwrap_err()
            .starts_with("the metadata")
    );
    let big = vec![b' '; MAX_METADATA + 1];
    assert!(parse(&big, IDP).is_err());
}
