//! The posted body, the ACS URL rules and the replay set.

use super::*;

const DASH: &str = "https://dash.example.com";

#[test]
fn the_body_gives_the_response_and_the_request() {
    let body = br#"{"SAMLResponse":"PHgv\nPg==","RequestId":"ONELOGIN_1","acsEndpoint":"/_opendistro/_security/saml/acs/idpinitiated"}"#;
    assert_eq!(
        posted(body).unwrap(),
        Posted {
            response: b"<x/>".to_vec(),
            request_id: Some("ONELOGIN_1".to_owned()),
            acs_endpoint: Some("/_opendistro/_security/saml/acs/idpinitiated".to_owned()),
        }
    );
    let bare = posted(br#"{"SAMLResponse":"PHgvPg==","RequestId":null,"acsEndpoint":""}"#).unwrap();
    assert_eq!((bare.request_id, bare.acs_endpoint), (None, None));
}

#[test]
fn a_bad_body_is_refused() {
    assert_eq!(posted(b"[]"), Err(Bad::Json));
    assert_eq!(posted(b"{"), Err(Bad::Json));
    assert_eq!(posted(br#"{"RequestId":"x"}"#), Err(Bad::Missing));
    assert_eq!(posted(br#"{"SAMLResponse":null}"#), Err(Bad::Missing));
    for (body, why) in [
        (&br#"{"SAMLResponse":1}"#[..], "not a string"),
        (
            br#"{"SAMLResponse":"PHgvPg==","RequestId":2}"#,
            "not a string",
        ),
        (br#"{"SAMLResponse":"!!"}"#, "not base64"),
    ] {
        assert!(
            matches!(posted(body), Err(Bad::Invalid(w)) if w.contains(why)),
            "{why}"
        );
    }
    let big = vec![b' '; MAX_BODY + 1];
    assert!(matches!(posted(&big), Err(Bad::Invalid(w)) if w.contains("too large")));
    const { assert!(MAX_BODY / 4 * 3 < MAX_RESPONSE) };
    let mut fits = b"{\"SAMLResponse\":\"".to_vec();
    fits.extend(std::iter::repeat_n(b'A', MAX_BODY - 20));
    fits.extend(b"\"}");
    assert!(posted(&fits).unwrap().response.len() < MAX_RESPONSE);
}

#[test]
fn the_acs_url_is_dashboards_own_or_a_resolved_endpoint_on_it() {
    assert_eq!(acs_url(DASH, None).unwrap(), format!("{DASH}{ACS_PATH}"));
    assert_eq!(
        acs_url("https://dash.example.com/", None).unwrap(),
        format!("{DASH}{ACS_PATH}")
    );
    assert_eq!(
        acs_url(
            "https://dash.example.com/base",
            Some("/base/_opendistro/_security/saml/acs/idpinitiated")
        )
        .unwrap(),
        "https://dash.example.com/base/_opendistro/_security/saml/acs/idpinitiated"
    );
    assert_eq!(
        acs_url(DASH, Some("_opendistro/_security/saml/acs")).unwrap(),
        format!("{DASH}{ACS_PATH}")
    );
    assert_eq!(
        acs_url(DASH, Some("HTTPS://DASH.example.com:443/x/saml/acs")).unwrap(),
        "HTTPS://DASH.example.com:443/x/saml/acs",
        "the origin compares normalised"
    );
    for (endpoint, why) in [
        (
            "https://evil.example.com/_opendistro/_security/saml/acs",
            "not on the Dashboards URL",
        ),
        (
            "http://dash.example.com/_opendistro/_security/saml/acs",
            "not on the Dashboards URL",
        ),
        (
            "https://dash.example.com:8443/_opendistro/_security/saml/acs",
            "not on the Dashboards URL",
        ),
        ("/api/v1/other", "not a SAML ACS path"),
        ("/saml/acs?next=x", "not a SAML ACS path"),
        ("https://dash example/acs", "not a URL"),
    ] {
        let err = acs_url(DASH, Some(endpoint)).unwrap_err();
        assert!(err.contains(why), "{endpoint}: {err}");
    }
    assert!(acs_url("not a url", Some("/saml/acs")).is_err());
}

#[test]
fn an_assertion_is_exchanged_once_while_usable() {
    let mut replay = Replay::default();
    assert!(replay.is_empty());
    assert!(replay.first_use("_a", 100, 10));
    assert!(
        !replay.first_use("_a", 100, 50),
        "a replay inside its window"
    );
    assert!(
        replay.first_use("_a", 200, 100),
        "usable again only once expired, when the time checks refuse it anyway"
    );
    assert_eq!(replay.len(), 1);
    for i in 0..MAX_REPLAY {
        assert!(replay.first_use(&format!("_{i}"), 1_000, 10));
    }
    assert_eq!(replay.len(), MAX_REPLAY);
    assert!(replay.first_use("_a", 1_000, 10), "the oldest was dropped");
    assert!(!replay.first_use(&format!("_{}", MAX_REPLAY - 1), 1_000, 10));
}

#[test]
fn only_a_post_to_authtoken_is_the_exchange() {
    use oss_rest::Method;
    assert!(is_exchange(
        Some(Method::Post),
        "/_plugins/_security/api/authtoken"
    ));
    assert!(is_exchange(
        Some(Method::Post),
        "/_opendistro/_security/api/authtoken"
    ));
    assert!(!is_exchange(
        Some(Method::Get),
        "/_plugins/_security/api/authtoken"
    ));
    assert!(!is_exchange(None, "/_plugins/_security/api/authtoken"));
    assert!(!is_exchange(
        Some(Method::Post),
        "/_plugins/_security/api/authtoken/x"
    ));
    assert!(!is_exchange(
        Some(Method::Post),
        "/_plugins/_security/authinfo"
    ));
    assert!(EXCHANGE_CALLER.contains(':'));
}
