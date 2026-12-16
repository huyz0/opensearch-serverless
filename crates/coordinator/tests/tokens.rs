//! API token documents: what a request may ask for, and what is stored.

use oss_coordinator::security::{ApiToken, Lists, parse_request, valid_id};

fn token() -> ApiToken {
    ApiToken {
        id: "0123456789abcdef".to_owned(),
        name: "ci \"bot\"".to_owned(),
        creator: "admin".to_owned(),
        roles: vec!["ops".to_owned()],
        created: 10,
        expires: Some(100),
        hash: "a".repeat(64),
        permissions: Lists::default(),
        role: None,
        deployment: None,
    }
}

#[test]
fn a_stored_token_keeps_the_deployment_that_issued_it() {
    let t = ApiToken {
        deployment: Some("main/dev".to_owned()),
        ..token()
    };
    let stored = t.to_stored();
    assert!(stored.contains(r#""deployment":"main/dev""#), "{stored}");
    assert_eq!(ApiToken::from_stored(stored.as_bytes()), Some(t));
    let odd = stored.replace(r#""deployment":"main/dev""#, r#""deployment":7"#);
    assert_eq!(ApiToken::from_stored(odd.as_bytes()), None);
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
        r#"{"name":"ci","cluster_permissions":"*"}"#,
        r#"{"name":"ci","cluster_permissions":[1]}"#,
        r#"{"name":"ci","cluster_permissions":[""]}"#,
        r#"{"name":"ci","index_permissions":[{"index_pattern":["a"]}]}"#,
        r#"{"name":"ci","index_permissions":[{"allowed_actions":["read"]}]}"#,
        r#"{"name":"ci","index_permissions":[{"index_pattern":["a"],"allowed_actions":["read"],"dls":"{}"}]}"#,
        r#"{"name":"ci","index_permissions":["a"]}"#,
        r#"{"name":"ci","expiration":1000,"duration_seconds":1}"#,
        r#"{"name":"ci","duration_seconds":0}"#,
        r#"{"name":"ci","duration_seconds":-1}"#,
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

// docs/specs/security-parity AC-84
#[test]
fn stock_permission_lists_are_read_stored_and_made_a_role() {
    let ok = parse_request(
        br#"{"name":"ci","cluster_permissions":["cluster:monitor/health"],
            "index_permissions":[{"index_pattern":["logs-*","docs"],"allowed_actions":["read"]}],
            "duration_seconds":60}"#,
    )
    .unwrap();
    assert_eq!(ok.lifetime, Some(60_000));
    assert_eq!(
        ok.permissions.cluster,
        vec!["cluster:monitor/health".to_owned()]
    );
    assert_eq!(
        ok.permissions.index,
        vec![(
            vec!["logs-*".to_owned(), "docs".to_owned()],
            vec!["read".to_owned()]
        )]
    );
    let role = ok.permissions.role();
    assert_eq!(role.cluster, vec!["cluster:monitor/health".to_owned()]);
    assert_eq!(role.indices.len(), 1);
    assert_eq!(
        role.indices[0].patterns,
        vec!["logs-*".to_owned(), "docs".to_owned()]
    );
    let mut t = token();
    t.permissions = ok.permissions.clone();
    t.role = Some(role);
    let stored = t.to_stored();
    assert!(
        stored.contains(r#""index_pattern":["logs-*","docs"]"#),
        "{stored}"
    );
    assert_eq!(ApiToken::from_stored(stored.as_bytes()), Some(t.clone()));
    let listed = t.render();
    assert!(
        listed.contains("cluster_permissions") && !listed.contains("hash"),
        "{listed}"
    );
    let plain = token().to_stored();
    assert!(!plain.contains("permissions"), "no lists, no keys: {plain}");
    let bad = stored.replace(r#""allowed_actions":["read"]"#, r#""allowed_actions":[]"#);
    assert!(
        ApiToken::from_stored(bad.as_bytes()).is_none(),
        "fails closed"
    );
}

// docs/specs/security-parity AC-84
#[test]
fn permission_lists_past_their_bounds_or_sent_twice_are_refused() {
    let many = |n: usize, item: &str| {
        let items: Vec<String> = (0..n).map(|i| format!("\"{item}{i}\"")).collect();
        items.join(",")
    };
    let index = |patterns: &str, actions: &str| {
        format!(r#"{{"index_pattern":[{patterns}],"allowed_actions":[{actions}]}}"#)
    };
    let one = index("\"d\"", "\"read\"");
    let long = "a".repeat(257);
    for body in [
        format!(
            r#"{{"name":"x","cluster_permissions":[{}]}}"#,
            many(33, "c")
        ),
        format!(r#"{{"name":"x","cluster_permissions":["{long}"]}}"#),
        r#"{"name":"x","cluster_permissions":[""]}"#.to_owned(),
        format!(
            r#"{{"name":"x","index_permissions":[{}]}}"#,
            vec![one.clone(); 17].join(",")
        ),
        format!(
            r#"{{"name":"x","index_permissions":[{}]}}"#,
            index(&many(33, "p"), "\"read\"")
        ),
        format!(
            r#"{{"name":"x","index_permissions":[{}]}}"#,
            index("\"d\"", &many(33, "a"))
        ),
        format!(r#"{{"name":"x","index_permissions":[{one}],"index_permissions":[{one}]}}"#),
        r#"{"name":"x","cluster_permissions":["a"],"cluster_permissions":["b"]}"#.to_owned(),
        r#"{"name":"x","duration_seconds":0}"#.to_owned(),
        r#"{"name":"x","duration_seconds":1.5}"#.to_owned(),
    ] {
        assert!(parse_request(body.as_bytes()).is_err(), "{body}");
    }
    // At the bounds, the lists are taken.
    let at = format!(
        r#"{{"name":"x","cluster_permissions":[{}],"index_permissions":[{}]}}"#,
        many(32, "c"),
        index(&many(32, "p"), &many(32, "a"))
    );
    assert!(parse_request(at.as_bytes()).is_ok());
}
