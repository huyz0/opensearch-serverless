use super::*;

#[test]
fn an_address_entry_is_an_ip_an_ip_and_port_or_a_bracketed_v6_and_port() {
    assert_eq!(parse_entry("198.51.100.7"), "198.51.100.7:0".parse().ok());
    assert_eq!(
        parse_entry("198.51.100.7:8080"),
        "198.51.100.7:8080".parse().ok()
    );
    assert_eq!(parse_entry("2001:db8::1"), "[2001:db8::1]:0".parse().ok());
    assert_eq!(
        parse_entry("[2001:db8::1]:443"),
        "[2001:db8::1]:443".parse().ok()
    );
    assert_eq!(parse_entry("unknown"), None);
    assert_eq!(parse_entry(""), None);
}

#[test]
fn a_user_name_is_utf8_bounded_and_free_of_control_characters() {
    assert_eq!(name(b"alice"), Some("alice"));
    assert_eq!(name(b""), None);
    assert_eq!(name(b"al\nice"), None);
    assert_eq!(name(&[0xff, 0xfe]), None);
    assert!(name("a".repeat(MAX_NAME_BYTES).as_bytes()).is_some());
    assert_eq!(name("a".repeat(MAX_NAME_BYTES + 1).as_bytes()), None);
}

fn settings() -> ProxySettings {
    ProxySettings {
        subjects: vec![Box::from("nginx")],
        subjects_dn: false,
        secret: None,
        user_header: "x-proxy-user".to_owned(),
        roles_header: "x-proxy-roles".to_owned(),
        separator: ",".to_owned(),
        attr_prefix: None,
    }
}

#[test]
fn only_a_listed_name_is_a_proxy() {
    let domain = ProxyDomain::new(settings(), Arc::new(|| 0));
    assert!(domain.lists(Some("nginx"), false));
    assert!(
        !domain.lists(Some("nginx"), true),
        "a DN never matches a list of values"
    );
    assert!(!domain.lists(Some("nginx2"), false));
    assert!(!domain.lists(None, false));
}

#[test]
fn wrong_secrets_share_one_bucket_that_throttles_after_five_in_the_window() {
    let domain = ProxyDomain::new(settings(), Arc::new(|| 0));
    for _ in 0..MAX_FAILURES {
        assert!(!domain.throttled(1_000));
        domain.failed(1_000);
    }
    assert!(domain.throttled(1_000));
    assert!(domain.throttled(1_000 + FAILURE_WINDOW_MILLIS - 1));
    assert!(!domain.throttled(1_000 + FAILURE_WINDOW_MILLIS));
    domain.failed(1_000 + FAILURE_WINDOW_MILLIS);
    assert!(!domain.throttled(1_000 + FAILURE_WINDOW_MILLIS));
}

#[test]
fn roles_are_split_trimmed_and_bounded_and_never_reserved() {
    let domain = ProxyDomain::new(settings(), Arc::new(|| 0));
    let roles = |values: &[&str]| domain.roles(values.iter().map(|v| v.as_bytes()));
    assert_eq!(roles(&[]), Some(vec![]));
    assert_eq!(
        roles(&[" a , ,b "]),
        Some(vec!["a".to_owned(), "b".to_owned()])
    );
    assert_eq!(roles(&["a", "b"]), None, "a repeated header");
    assert_eq!(
        roles(&[&vec!["r"; MAX_ROLES].join(",")]).map(|r| r.len()),
        Some(MAX_ROLES)
    );
    assert_eq!(roles(&[&vec!["r"; MAX_ROLES + 1].join(",")]), None);
    assert!(roles(&[&"r".repeat(MAX_NAME_BYTES)]).is_some());
    assert_eq!(roles(&[&"r".repeat(MAX_NAME_BYTES + 1)]), None);
    assert_eq!(roles(&["a\u{7}b"]), None, "a control character");
    assert_eq!(roles(&["cert:CN=x"]), None, "a certificate identity's role");
    assert_eq!(roles(&["token:x"]), None);
    assert_eq!(domain.roles([&[0xffu8][..]].into_iter()), None, "not UTF-8");
}

#[test]
fn attributes_are_named_as_stock_bounded_and_end_with_the_user_name() {
    let attrs = |pairs: &[(&str, &str)]| {
        attributes(
            pairs.iter().map(|(n, v)| (n.as_bytes(), v.as_bytes())),
            "alice",
        )
    };
    let got = attrs(&[("Dept", "eng"), ("username", "mallory")]).expect("fits");
    let names: Vec<&str> = got.iter().map(|(n, _)| &**n).collect();
    assert_eq!(names, ["attr.proxy.dept", "attr.proxy.username"]);
    assert_eq!(&*got[1].1, "alice", "the user header names the user");
    assert_eq!(attrs(&[("a", "1"), ("A", "2")]), None, "a repeated name");
    assert!(attrs(&[("a", &"v".repeat(MAX_ATTRIBUTE_BYTES))]).is_some());
    assert_eq!(attrs(&[("a", &"v".repeat(MAX_ATTRIBUTE_BYTES + 1))]), None);
    assert_eq!(attrs(&[("a", "x\ty")]), None, "a control character");
    let names: Vec<String> = (0..=MAX_ATTRIBUTES).map(|i| format!("a{i}")).collect();
    let many: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "v")).collect();
    assert!(attrs(&many[..MAX_ATTRIBUTES]).is_some());
    assert_eq!(attrs(&many), None);
}

// docs/specs/security-parity AC-28: a credential parameter never hides a route's parameter.
#[test]
fn a_token_parameter_a_route_or_every_route_takes_is_refused() {
    let router = || {
        let ok = |_: &mut oss_rest::Request<'_>, resp: &mut oss_rest::Response<'_>| {
            resp.send(200, oss_rest::JSON, b"{}")
        };
        oss_rest::Router::new()
            .route(oss_rest::Method::Get, "/a", &["q"], ok)
            .expect("route")
    };
    assert_eq!(free_token_param(&router()), Ok(()), "no parameter set");
    for name in ["q", "pretty", "filter_path"] {
        assert!(
            free_token_param(&router().with_token_param(name)).is_err(),
            "{name}"
        );
    }
    let free = router().with_token_param("access_token");
    assert_eq!(free_token_param(&free), Ok(()));
}
