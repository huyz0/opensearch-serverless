//! The response checks, each refusal planted in an otherwise valid response signed by a test IdP,
//! and the JDK-signed fixture accepted untouched.

use super::*;
use crate::security_saml::test_idp::{ACS, BASE, IDP, Idp, NOW, REQUEST, SP};

fn expect() -> Expect<'static> {
    Expect {
        idp: IDP,
        sp: SP,
        acs: ACS,
        request_id: Some(REQUEST),
        now: NOW,
    }
}

fn edited(edits: &[(&str, &str)]) -> String {
    let mut xml = BASE.to_owned();
    for (from, to) in edits {
        assert!(xml.contains(from), "{from}");
        xml = xml.replacen(from, to, 1);
    }
    xml
}

/// The base response with `edits`, its assertion signed.
fn run(edits: &[(&str, &str)]) -> Result<Login, String> {
    run_with(edits, &expect())
}

fn run_with(edits: &[(&str, &str)], expect: &Expect<'_>) -> Result<Login, String> {
    let idp = Idp::new();
    let xml = idp.sign(&edited(edits), "_assert1");
    check(xml.as_bytes(), &[idp.public()], expect)
}

fn refused(edits: &[(&str, &str)], why: &str) {
    let err = run(edits).unwrap_err();
    assert!(err.contains(why), "{edits:?}: {err}");
}

#[test]
fn a_signed_assertion_gives_its_claims() {
    let login = run(&[]).unwrap();
    assert_eq!(
        login,
        Login {
            assertion_id: "_assert1".to_owned(),
            // The confirmation and the conditions both end at 10:05:00, plus the drift.
            usable_until: NOW + 240 + DRIFT,
            name_id: Some("alice@example.com".to_owned()),
            name_id_format: Some(
                "urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified".to_owned()
            ),
            session_index: Some("_sess1".to_owned()),
            session_end: Some(NOW + 8 * 3600 - 60),
            attributes: vec![(
                "roles".to_owned(),
                vec!["admin".to_owned(), "reader".to_owned()]
            )],
        }
    );
    assert_eq!(login.attribute("roles").unwrap().len(), 2);
    assert_eq!(login.attribute("mail"), None);
}

#[test]
fn the_jdk_signed_fixture_verifies_with_its_certificate() {
    let xml = include_bytes!("../../../xmldsig/fixtures/saml/rsa-assertion.xml");
    let cert = include_bytes!("../../../xmldsig/fixtures/rsa.der");
    let key = PublicKey::from_certificate(cert).unwrap();
    let login = check(xml, &[key], &expect()).unwrap();
    assert_eq!(login.name_id.as_deref(), Some("alice@example.com"));
    let other = Idp::new().public();
    assert!(
        check(xml, &[other], &expect()).is_err(),
        "another key refuses it"
    );
}

#[test]
fn the_response_or_both_may_carry_the_signature() {
    let idp = Idp::new();
    let by_response = idp.sign(BASE, "_resp1");
    assert!(check(by_response.as_bytes(), &[idp.public()], &expect()).is_ok());
    let both = idp.sign(&idp.sign(BASE, "_assert1"), "_resp1");
    assert!(check(both.as_bytes(), &[idp.public()], &expect()).is_ok());
    // Keys are tried in turn, as for a certificate rollover.
    let keys = [Idp::new().public(), idp.public()];
    assert!(check(both.as_bytes(), &keys, &expect()).is_ok());
    let err = check(BASE.as_bytes(), &[idp.public()], &expect()).unwrap_err();
    assert!(err.contains("neither"), "{err}");
}

#[test]
fn a_change_after_signing_or_another_key_is_refused() {
    let idp = Idp::new();
    let xml = idp.sign(BASE, "_assert1").replacen("alice@", "admin@", 1);
    assert!(
        check(xml.as_bytes(), &[idp.public()], &expect())
            .unwrap_err()
            .contains("signature")
    );
    let fresh = idp.sign(BASE, "_assert1");
    assert!(check(fresh.as_bytes(), &[Idp::new().public()], &expect()).is_err());
    // A signed response with a signature that fails is refused even beside a good one.
    let both = idp
        .sign(&idp.sign(BASE, "_assert1"), "_resp1")
        .replacen("_sess1", "_sess2", 1);
    assert!(check(both.as_bytes(), &[idp.public()], &expect()).is_err());
}

#[test]
fn the_envelope_is_checked_before_the_assertion() {
    refused(
        &[
            ("<samlp:Response ", "<samlp:Other "),
            ("</samlp:Response>", "</samlp:Other>"),
        ],
        "not a samlp:Response",
    );
    refused(
        &[(
            r#"Version="2.0" IssueInstant="2026-12-07T10:00:00Z" Destination"#,
            r#"Version="1.1" IssueInstant="2026-12-07T10:00:00Z" Destination"#,
        )],
        "SAML 2.0",
    );
    refused(&[("status:Success", "status:Requester")], "the status is");
    refused(
        &[(
            r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/>"#,
            "",
        )],
        "no StatusCode",
    );
    refused(
        &[(
            "<saml:Issuer>http://idp.example.com/metadata</saml:Issuer><samlp:Status>",
            "<saml:Issuer>http://evil</saml:Issuer><samlp:Status>",
        )],
        "Issuer [http://evil]",
    );
    refused(
        &[("saml/acs\" InResponseTo", "saml/other\" InResponseTo")],
        "Destination",
    );
    refused(
        &[("InResponseTo=\"ONELOGIN_req1\">", "InResponseTo=\"other\">")],
        "InResponseTo [other]",
    );
    // Without a response Issuer or Destination the response is still accepted, as in stock.
    assert!(
        run(&[
            (
                "<saml:Issuer>http://idp.example.com/metadata</saml:Issuer><samlp:Status>",
                "<samlp:Status>"
            ),
            (
                r#" Destination="https://dash.example.com/_opendistro/_security/saml/acs""#,
                ""
            ),
        ])
        .is_ok()
    );
}

#[test]
fn a_reply_needs_its_request_and_an_unsolicited_login_has_none() {
    let mut e = expect();
    e.request_id = None;
    let err = run_with(&[], &e).unwrap_err();
    assert!(err.contains("did not name"), "{err}");
    let idp_initiated = [
        (r#" InResponseTo="ONELOGIN_req1">"#, ">"),
        (
            r#"InResponseTo="ONELOGIN_req1" NotOnOrAfter"#,
            "NotOnOrAfter",
        ),
    ];
    assert!(run_with(&idp_initiated, &e).is_ok());
    assert!(
        run(&idp_initiated)
            .unwrap_err()
            .contains("answers no request"),
        "a named request id must be answered, as java-saml checks"
    );
    let response_only = [(
        r#"InResponseTo="ONELOGIN_req1" NotOnOrAfter"#,
        "NotOnOrAfter",
    )];
    assert!(
        run(&response_only).is_ok(),
        "the confirmation may leave it out when the response names it"
    );
    let confirmation_only = [(r#" InResponseTo="ONELOGIN_req1">"#, ">")];
    assert!(
        run_with(&confirmation_only, &e)
            .unwrap_err()
            .contains("did not name")
    );
}

#[test]
fn exactly_one_plain_assertion_is_read() {
    refused(
        &[(
            "</saml:Assertion>",
            "</saml:Assertion><saml:Assertion ID=\"_x\" Version=\"2.0\"/>",
        )],
        "more than one assertion",
    );
    refused(
        &[(
            "</samlp:Status>",
            "</samlp:Status><saml:EncryptedAssertion/>",
        )],
        "encrypted",
    );
    refused(
        &[(
            "</saml:AttributeStatement>",
            "<saml:EncryptedAttribute/></saml:AttributeStatement>",
        )],
        "encrypted",
    );
    refused(
        &[
            ("<saml:Assertion ", "<samlp:Extensions><saml:Assertion "),
            ("</saml:Assertion>", "</saml:Assertion></samlp:Extensions>"),
        ],
        "not a child",
    );
    let err = check(
        edited(&[])
            .replace("saml:Assertion", "saml:Other")
            .as_bytes(),
        &[],
        &expect(),
    )
    .unwrap_err();
    assert!(err.contains("no assertion"), "{err}");
    refused(
        &[(
            "<saml:Issuer>http://idp.example.com/metadata</saml:Issuer><saml:Subject>",
            "<saml:Issuer>http://evil</saml:Issuer><saml:Subject>",
        )],
        "Issuer [http://evil]",
    );
}

#[test]
fn an_assertion_without_an_issuer_is_refused() {
    let xml = edited(&[(
        "<saml:Issuer>http://idp.example.com/metadata</saml:Issuer><saml:Subject>",
        "<saml:Subject>",
    )]);
    let idp = Idp::new();
    let signed = idp.sign(&xml, "_resp1");
    let err = check(signed.as_bytes(), &[idp.public()], &expect()).unwrap_err();
    assert!(err.contains("no Issuer"), "{err}");
}

#[test]
fn a_signature_elsewhere_is_refused() {
    let idp = Idp::new();
    let xml = idp.sign(BASE, "_assert1");
    let start = xml.find("<ds:Signature").unwrap();
    let end = xml.find("</ds:Signature>").unwrap() + "</ds:Signature>".len();
    let sig = &xml[start..end];
    let moved = format!("{}{}", &xml[..start], &xml[end..]).replacen(
        "</saml:Subject>",
        &format!("{sig}</saml:Subject>"),
        1,
    );
    let err = check(moved.as_bytes(), &[idp.public()], &expect()).unwrap_err();
    assert!(err.contains("outside"), "{err}");
}

#[test]
fn conditions_hold_with_drift_and_name_the_audience() {
    refused(
        &[(
            r#"NotBefore="2026-12-07T09:55:00Z""#,
            r#"NotBefore="2026-12-07T10:04:01Z""#,
        )],
        "not yet valid",
    );
    assert!(
        run(&[(
            r#"NotBefore="2026-12-07T09:55:00Z""#,
            r#"NotBefore="2026-12-07T10:04:00Z""#
        )])
        .is_ok(),
        "within the drift"
    );
    refused(
        &[(
            r#"NotBefore="2026-12-07T09:55:00Z" NotOnOrAfter="2026-12-07T10:05:00Z""#,
            r#"NotBefore="2026-12-07T09:55:00Z" NotOnOrAfter="2026-12-07T09:58:00Z""#,
        )],
        "expired",
    );
    assert!(
        run(&[(
            r#"NotBefore="2026-12-07T09:55:00Z" NotOnOrAfter="2026-12-07T10:05:00Z""#,
            r#"NotBefore="2026-12-07T09:55:00Z" NotOnOrAfter="2026-12-07T09:58:01Z""#
        )])
        .is_ok()
    );
    refused(
        &[(
            "<saml:Audience>https://dash.example.com</saml:Audience>",
            "<saml:Audience>https://other</saml:Audience>",
        )],
        "audience",
    );
    assert!(run(&[("<saml:Audience>https://dash.example.com</saml:Audience>", "<saml:Audience>https://other</saml:Audience><saml:Audience> https://dash.example.com </saml:Audience>")]).is_ok());
    let without = run(&[(r#"<saml:Conditions NotBefore="2026-12-07T09:55:00Z" NotOnOrAfter="2026-12-07T10:05:00Z"><saml:AudienceRestriction><saml:Audience>https://dash.example.com</saml:Audience></saml:AudienceRestriction></saml:Conditions>"#, "")]).unwrap();
    assert_eq!(without.usable_until, NOW + 240 + DRIFT);
    let shorter = run(&[(
        r#"NotBefore="2026-12-07T09:55:00Z" NotOnOrAfter="2026-12-07T10:05:00Z""#,
        r#"NotOnOrAfter="2026-12-07T10:02:00Z""#,
    )])
    .unwrap();
    assert_eq!(
        shorter.usable_until,
        NOW + 60 + DRIFT,
        "the earlier end bounds the replay entry"
    );
    refused(
        &[(
            r#"NotBefore="2026-12-07T09:55:00Z""#,
            r#"NotBefore="yesterday""#,
        )],
        "not a dateTime",
    );
}

#[test]
fn a_bearer_confirmation_must_name_the_acs_and_be_current() {
    let data = r#"<saml:SubjectConfirmationData InResponseTo="ONELOGIN_req1" NotOnOrAfter="2026-12-07T10:05:00Z" Recipient="https://dash.example.com/_opendistro/_security/saml/acs"/>"#;
    refused(
        &[(
            "Recipient=\"https://dash.example.com/_opendistro/_security/saml/acs\"",
            "Recipient=\"https://x/acs\"",
        )],
        "Recipient [https://x/acs]",
    );
    refused(
        &[(
            " Recipient=\"https://dash.example.com/_opendistro/_security/saml/acs\"",
            "",
        )],
        "without a Recipient",
    );
    refused(
        &[(
            r#" NotOnOrAfter="2026-12-07T10:05:00Z" Recipient"#,
            " Recipient",
        )],
        "without NotOnOrAfter",
    );
    refused(
        &[(
            r#"NotOnOrAfter="2026-12-07T10:05:00Z" Recipient"#,
            r#"NotOnOrAfter="2026-12-07T09:58:00Z" Recipient"#,
        )],
        "confirmation has expired",
    );
    refused(
        &[(
            r#"InResponseTo="ONELOGIN_req1" NotOnOrAfter"#,
            r#"NotBefore="2026-12-07T10:05:00Z" InResponseTo="ONELOGIN_req1" NotOnOrAfter"#,
        )],
        "not yet valid",
    );
    refused(&[(data, "")], "without data");
    refused(&[("cm:bearer", "cm:holder-of-key")], "no bearer");
    refused(
        &[(
            r#"InResponseTo="ONELOGIN_req1" NotOnOrAfter"#,
            r#"InResponseTo="other" NotOnOrAfter"#,
        )],
        "InResponseTo [other]",
    );
    // One good confirmation is enough beside a bad one.
    let bad = r#"<saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"><saml:SubjectConfirmationData NotOnOrAfter="2026-12-07T10:30:00Z" Recipient="https://x"/></saml:SubjectConfirmation>"#;
    assert!(run(&[("</saml:NameID>", &format!("</saml:NameID>{bad}"))]).is_ok());
    let later = r#"<saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"><saml:SubjectConfirmationData NotOnOrAfter="2026-12-07T10:30:00Z" Recipient="https://dash.example.com/_opendistro/_security/saml/acs"/></saml:SubjectConfirmation>"#;
    let both = run(&[("</saml:Subject>", &format!("{later}</saml:Subject>"))]).unwrap();
    assert_eq!(
        both.usable_until,
        NOW + 240 + DRIFT,
        "the conditions still bound it"
    );
}

#[test]
fn the_subject_needs_a_name_id() {
    refused(
        &[(
            r#"<saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified">alice@example.com</saml:NameID>"#,
            "",
        )],
        "no NameID",
    );
    let idp = Idp::new();
    let start = BASE.find("<saml:Subject>").unwrap();
    let end = BASE.find("</saml:Subject>").unwrap() + "</saml:Subject>".len();
    let xml = idp.sign(&format!("{}{}", &BASE[..start], &BASE[end..]), "_assert1");
    assert!(
        check(xml.as_bytes(), &[idp.public()], &expect())
            .unwrap_err()
            .contains("no Subject")
    );
    let unformatted = run(&[(
        r#" Format="urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified""#,
        "",
    )])
    .unwrap();
    assert_eq!(unformatted.name_id_format, None);
}

#[test]
fn the_session_must_not_have_ended() {
    refused(
        &[(
            r#"SessionNotOnOrAfter="2026-12-07T18:00:00Z""#,
            r#"SessionNotOnOrAfter="2026-12-07T09:57:00Z""#,
        )],
        "session has ended",
    );
    let open = run(&[(
        r#" SessionIndex="_sess1" SessionNotOnOrAfter="2026-12-07T18:00:00Z""#,
        "",
    )])
    .unwrap();
    assert_eq!((open.session_index, open.session_end), (None, None));
    let start = BASE.find("<saml:AuthnStatement").unwrap();
    let end = BASE.find("</saml:AuthnStatement>").unwrap() + "</saml:AuthnStatement>".len();
    let idp = Idp::new();
    let xml = idp.sign(&format!("{}{}", &BASE[..start], &BASE[end..]), "_assert1");
    let none = check(xml.as_bytes(), &[idp.public()], &expect()).unwrap();
    assert_eq!((none.session_index, none.session_end), (None, None));
}

#[test]
fn attributes_are_read_once_each() {
    let second = r#"<saml:Attribute Name="mail"><saml:AttributeValue>a@x</saml:AttributeValue></saml:Attribute>"#;
    let login = run(&[(
        "</saml:AttributeStatement>",
        &format!("{second}</saml:AttributeStatement>"),
    )])
    .unwrap();
    assert_eq!(login.attribute("mail"), Some(&["a@x".to_owned()][..]));
    refused(
        &[(
            "</saml:AttributeStatement>",
            r#"<saml:Attribute Name="roles"/></saml:AttributeStatement>"#,
        )],
        "appears twice",
    );
    refused(
        &[(
            "</saml:AttributeStatement>",
            "<saml:Attribute/></saml:AttributeStatement>",
        )],
        "without a Name",
    );
}

#[test]
fn malformed_or_oversized_input_is_refused_before_any_check() {
    assert!(check(b"<x", &[], &expect()).is_err());
    let big = vec![b' '; MAX_RESPONSE + 1];
    assert!(
        check(&big, &[], &expect())
            .unwrap_err()
            .contains("too large")
    );
}
