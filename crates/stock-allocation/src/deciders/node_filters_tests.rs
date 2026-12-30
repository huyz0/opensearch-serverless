use oss_stock_cluster_state::wire::settings::{SettingValue, Settings};
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::version::WireVersion;

use super::*;

fn node() -> DiscoveryNode {
    DiscoveryNode {
        name: "data-1".into(),
        id: "n1".into(),
        ephemeral_id: "e".into(),
        host_name: "h1".into(),
        host_address: "10.0.0.11".into(),
        address: TransportAddress {
            ip: "10.0.1.11".parse().unwrap(),
            host: "10.0.1.11".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: vec![("zone".into(), "a".into())],
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

fn settings(pairs: &[(&str, SettingValue)]) -> Settings {
    let mut s = Settings::default();
    for (k, v) in pairs {
        s.0.insert((*k).to_owned(), v.clone());
    }
    s
}

fn text(v: &str) -> SettingValue {
    SettingValue::String(v.to_owned())
}

fn filters(op: Op, pairs: &[(&str, SettingValue)]) -> Option<NodeFilters> {
    NodeFilters::from_settings(&settings(pairs), "p.", op)
}

#[test]
fn glob_is_javas() {
    assert!(glob("*", "") && glob("", "") && !glob("", "a"));
    assert!(glob("a*", "abc") && glob("*c", "abc") && glob("*b*", "abc") && glob("a*c", "abc"));
    assert!(!glob("a*d", "abc") && !glob("b*", "abc") && glob("a**c", "abc"));
    assert!(glob("10.0.0.*", "10.0.0.11") && !glob("10.0.0.1", "10.0.0.11"));
    assert!(glob("a*b*c", "aXbYbZc") && !glob("a*b*c", "aXbYbZ"));
}

#[test]
fn every_key_matches_its_node_field() {
    let n = node();
    let hit = |key: &str, value: &str| filters(Op::And, &[(key, text(value))]).unwrap().matches(&n);
    assert!(hit("p._ip", "10.0.0.11") && hit("p._ip", "10.0.1.*") && !hit("p._ip", "10.9.*"));
    assert!(hit("p._host_ip", "10.0.0.11") && !hit("p._host_ip", "10.0.1.11"));
    assert!(hit("p._publish_ip", "10.0.1.11") && !hit("p._publish_ip", "10.0.0.11"));
    assert!(hit("p._host", "h*") && hit("p._host", "10.0.0.11") && !hit("p._host", "x"));
    assert!(hit("p._id", "n1") && !hit("p._id", "n*"));
    assert!(hit("p._name", "data-*") && hit("p.name", "data-1") && !hit("p._name", "x"));
    assert!(hit("p.zone", "a") && !hit("p.zone", "b") && !hit("p.rack", "r1"));
}

#[test]
fn and_needs_every_value_or_needs_one() {
    let n = node();
    let and = filters(Op::And, &[("p.zone", text("a,b"))]).unwrap();
    let or = filters(Op::Or, &[("p.zone", text("b, a"))]).unwrap();
    assert!(!and.matches(&n) && or.matches(&n));
    let or_missing = filters(Op::Or, &[("p.rack", text("r1")), ("p._id", text("x"))]).unwrap();
    assert!(!or_missing.matches(&n));
    let and_ips = filters(Op::And, &[("p._ip", text("10.*")), ("p._id", text("n1"))]).unwrap();
    assert!(and_ips.matches(&n));
    let or_ips = filters(
        Op::Or,
        &[
            ("p._host_ip", text("9.*")),
            ("p._publish_ip", text("10.0.1.11")),
        ],
    )
    .unwrap();
    assert!(or_ips.matches(&n));
    let or_none = filters(Op::Or, &[("p._ip", text("9.*")), ("p._host", text("x"))]).unwrap();
    assert!(!or_none.matches(&n));
}

#[test]
fn tier_empty_and_null_values_are_dropped() {
    assert!(filters(Op::Or, &[("p._tier", text("hot"))]).is_none());
    assert!(filters(Op::Or, &[("p.zone", text(" , "))]).is_none());
    assert!(
        filters(
            Op::Or,
            &[("p.zone", SettingValue::Null), ("q.zone", text("a"))]
        )
        .is_none()
    );
    let listed = filters(
        Op::Or,
        &[("p.zone", SettingValue::List(vec!["a".into(), "b".into()]))],
    )
    .unwrap();
    assert_eq!(listed.to_string(), "zone:\"a OR b\"");
    let two = filters(Op::And, &[("p.zone", text("a")), ("p.rack", text("r1,r2"))]).unwrap();
    // Java's HashMap order: "rack" before "zone" by bucket.
    assert_eq!(two.to_string(), "rack:\"r1 AND r2\",zone:\"a\"");
}
