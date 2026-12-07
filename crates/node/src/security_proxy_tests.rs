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
    assert!(domain.lists(Some("nginx")));
    assert!(!domain.lists(Some("nginx2")));
    assert!(!domain.lists(None));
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
