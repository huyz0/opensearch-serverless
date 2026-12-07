//! The redirect-binding requests, read back by inflating them, and the header quoting against
//! the JDK's `URLEncoder` and commons `escapeJava`.
// ARITH: the percent decoder steps through a short test URL; an overflow panics the test,
// which fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

use std::io::Read as _;

use oss_xmldsig::{Document, Limits};

use super::*;

const SP_ID: &str = "https://dash.example.com";
const ACS: &str = "https://dash.example.com/_opendistro/_security/saml/acs";

fn sp() -> Sp<'static> {
    Sp {
        entity_id: SP_ID,
        acs: ACS,
    }
}

/// The XML a redirect URL carries.
fn carried(url: &str) -> String {
    let value = url.split("SAMLRequest=").nth(1).unwrap();
    let mut decoded = String::new();
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            decoded.push(char::from(
                u8::from_str_radix(&value[i + 1..i + 3], 16).unwrap(),
            ));
            i += 3;
        } else {
            decoded.push(char::from(bytes[i]));
            i += 1;
        }
    }
    let raw = STANDARD.decode(decoded).unwrap();
    let mut xml = String::new();
    flate2::read::DeflateDecoder::new(&raw[..])
        .read_to_string(&mut xml)
        .unwrap();
    xml
}

#[test]
fn ids_are_random_and_never_start_with_a_digit() {
    let a = new_id().unwrap();
    let b = new_id().unwrap();
    assert_ne!(a, b);
    assert_eq!(a.len(), "ONELOGIN_".len() + 32);
    assert!(a.starts_with("ONELOGIN_"));
    assert!(a[9..].bytes().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn the_authn_request_asks_for_a_post_to_the_acs() {
    let xml = authn_request(&sp(), "https://idp/sso", "ONELOGIN_1", 1_796_637_660, true);
    let url = redirect("https://idp/sso", &xml).unwrap();
    assert!(url.starts_with("https://idp/sso?SAMLRequest="));
    let back = carried(&url);
    assert_eq!(back, xml);
    let doc = Document::parse(back.as_bytes(), Limits::default()).unwrap();
    assert!(doc.is(0, SAMLP, "AuthnRequest"));
    for (name, want) in [
        ("ID", "ONELOGIN_1"),
        ("Version", "2.0"),
        ("IssueInstant", "2026-12-07T10:01:00Z"),
        ("ForceAuthn", "true"),
        (
            "ProtocolBinding",
            "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST",
        ),
        ("AssertionConsumerServiceURL", ACS),
        ("Destination", "https://idp/sso"),
    ] {
        assert_eq!(doc.attr(0, name), Some(want), "{name}");
    }
    let children: Vec<usize> = doc.child_elements(0).collect();
    assert_eq!(doc.text(children[0]).as_deref(), Some(SP_ID));
    assert!(doc.is(children[1], SAMLP, "NameIDPolicy"));
    assert_eq!(doc.attr(children[1], "AllowCreate"), Some("true"));
    assert_eq!(doc.attr(children[1], "Format"), Some(UNSPECIFIED));
    let unforced = authn_request(&sp(), "https://idp/sso", "ONELOGIN_1", 0, false);
    assert!(!unforced.contains("ForceAuthn"));
    assert!(unforced.contains("IssueInstant=\"1970-01-01T00:00:00Z\""));
}

#[test]
fn a_query_in_the_endpoint_is_joined_with_an_ampersand() {
    assert!(
        redirect("https://idp/sso?tenant=a", "<x/>")
            .unwrap()
            .starts_with("https://idp/sso?tenant=a&SAMLRequest=")
    );
    assert!(
        redirect("https://idp/sso?", "<x/>")
            .unwrap()
            .starts_with("https://idp/sso?SAMLRequest=")
    );
}

#[test]
fn the_logout_request_names_the_user_and_session() {
    let who = Logout {
        name_id: "a<b>&\"c'",
        format: Some("urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress"),
        session_index: Some("_s1"),
    };
    let xml = logout_request(&sp(), "https://idp/slo", "ONELOGIN_2", 1_796_637_660, &who);
    let back = carried(&redirect("https://idp/slo", &xml).unwrap());
    let doc = Document::parse(back.as_bytes(), Limits::default()).unwrap();
    assert!(doc.is(0, SAMLP, "LogoutRequest"));
    assert_eq!(doc.attr(0, "Destination"), Some("https://idp/slo"));
    let children: Vec<usize> = doc.child_elements(0).collect();
    assert_eq!(doc.text(children[0]).as_deref(), Some(SP_ID));
    assert!(doc.is(children[1], SAML, "NameID"));
    assert_eq!(doc.text(children[1]).as_deref(), Some("a<b>&\"c'"));
    assert_eq!(doc.attr(children[1], "Format"), who.format);
    assert_eq!(doc.text(children[2]).as_deref(), Some("_s1"));
    let bare = logout_request(
        &sp(),
        "https://idp/slo",
        "ONELOGIN_2",
        0,
        &Logout {
            name_id: "n",
            format: None,
            session_index: None,
        },
    );
    assert!(!bare.contains("Format") && !bare.contains("SessionIndex"));
}

#[test]
fn encoding_matches_the_jdk() {
    // URLEncoder.encode("a b+/=~*-._é!'()", "UTF-8") on JDK 21.
    assert_eq!(
        form_encode("a b+/=~*-._é!'()"),
        "a+b%2B%2F%3D%7E*-._%C3%A9%21%27%28%29"
    );
    assert_eq!(
        escape_java("a\"b\\c\u{8}\n\t\u{c}\r\u{1}\u{7f}é😀/"),
        "a\\\"b\\\\c\\b\\n\\t\\f\\r\\u0001\u{7f}\\u00E9\\uD83D\\uDE00/"
    );
    assert_eq!(
        challenge("https://i/s?SAMLRequest=x\"", "ONELOGIN_1"),
        "X-Security-IdP realm=\"OpenSearch Security\" location=\"https://i/s?SAMLRequest=x\\\"\" requestId=\"ONELOGIN_1\""
    );
}
