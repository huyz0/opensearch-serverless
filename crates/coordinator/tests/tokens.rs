//! API token documents: what a request may ask for, and what is stored.

use oss_coordinator::security::{ApiToken, parse_request, valid_id};

fn token() -> ApiToken {
    ApiToken {
        id: "0123456789abcdef".to_owned(),
        name: "ci \"bot\"".to_owned(),
        creator: "admin".to_owned(),
        roles: vec!["ops".to_owned()],
        created: 10,
        expires: Some(100),
        hash: "a".repeat(64),
    }
}

#[test]
fn a_stored_token_round_trips_and_lists_without_its_hash() {
    let t = token();
    assert_eq!(
        ApiToken::from_stored(t.to_stored().as_bytes()),
        Some(t.clone())
    );
    assert!(!t.render().contains("hash"));
    assert!(t.render().contains("ci"));
}

#[test]
fn a_token_expires_at_its_time_and_never_without_one() {
    let mut t = token();
    assert!(t.live(99) && !t.live(100));
    t.expires = None;
    assert!(t.live(u64::MAX));
}

#[test]
fn a_document_that_does_not_check_is_no_token() {
    for bad in [
        "not json".to_owned(),
        token().to_stored().replace("0123456789abcdef", "XYZ"),
        token().to_stored().replace(&"a".repeat(64), "short"),
        token()
            .to_stored()
            .replace("\"roles\":[\"ops\"]", "\"roles\":[1]"),
    ] {
        assert!(ApiToken::from_stored(bad.as_bytes()).is_none(), "{bad}");
    }
    assert!(valid_id("0123456789abcdef") && !valid_id("0123456789ABCDEF"));
}

#[test]
fn a_request_names_roles_and_a_lifetime() {
    let ok = parse_request(br#"{"name":"ci","roles":["ops"],"expiration":60000}"#).unwrap();
    assert_eq!(
        (ok.name.as_str(), ok.roles.len(), ok.lifetime),
        ("ci", 1, Some(60000))
    );
    assert!(parse_request(br#"{"name":"ci"}"#).is_ok());
}

#[test]
fn what_this_server_does_not_honour_is_refused() {
    for body in [
        r#"{"name":"ci","cluster_permissions":["*"]}"#,
        r#"{"name":"ci","index_permissions":[]}"#,
        r#"{"roles":[]}"#,
        r#"{"name":""}"#,
        r#"{"name":"ci","roles":[1]}"#,
        r#"{"name":"ci","roles":["a","b","c","d","e","f","g","h","i"]}"#,
        r#"{"name":"ci","expiration":0}"#,
        r#"{"name":"ci","expiration":99999999999999}"#,
        r#"{"name":"ci","extra":1}"#,
        "[]",
    ] {
        assert_eq!(
            parse_request(body.as_bytes()).unwrap_err().status,
            400,
            "{body}"
        );
    }
}
