//! A lease's `caps`: what the node's build serves, for the check that every
//! live node serves `ebs` indices (docs/specs/ebs-accept/SPEC.md, AC-2).

// ARITH: sizes here are a lease's, far from overflow; an overflow panics
// the test in a debug build, which fails it.
#![allow(clippy::disallowed_methods, clippy::arithmetic_side_effects)]

use oss_format::{Caps, MAX_LEASE_BYTES, NodeLease, decode_digest, encode_digest};

fn written(lease: &NodeLease) -> String {
    let mut buf = vec![0u8; MAX_LEASE_BYTES];
    let n = lease.write(&mut buf).unwrap();
    buf.truncate(n);
    String::from_utf8(buf).unwrap()
}

const BASE: &str = r#""node_id":"n","ephemeral_id":"e","address":"a""#;

// docs/specs/ebs-accept AC-2
#[test]
fn a_lease_without_caps_writes_as_before_and_a_java_lease_has_none() {
    let plain = NodeLease::new("n1", "e1", "a", 5);
    assert_eq!(
        written(&plain),
        r#"{"node_id":"n1","ephemeral_id":"e1","address":"a","roles":[],"expires_at_millis":5}"#
    );
    let java = NodeLease::parse(format!(r#"{{{BASE},"version":"3.1.0"}}"#).as_bytes()).unwrap();
    assert_eq!(java.caps, Caps::default());
    assert!(!java.caps.ebs);
}

// docs/specs/ebs-accept AC-2
#[test]
fn this_builds_caps_round_trip_and_through_a_digest() {
    let mut lease = NodeLease::new("n1", "e1", "a", 5);
    lease.caps = Caps::THIS_BUILD;
    let text = written(&lease);
    assert!(text.ends_with(r#""caps":["ebs"]}"#), "{text}");
    let read = NodeLease::parse(text.as_bytes()).unwrap();
    assert!(read.caps.ebs);
    assert_eq!(read, lease);
    let leases = vec![lease];
    let mut buf = vec![0u8; 4 * MAX_LEASE_BYTES];
    let n = encode_digest(9, &leases, &mut buf).unwrap();
    assert_eq!(decode_digest(buf.get(..n).unwrap()).unwrap().leases, leases);
}

// docs/specs/ebs-accept AC-2
#[test]
fn unknown_words_are_skipped_another_shape_reads_as_none_and_a_repeat_is_refused() {
    let mixed = format!(r#"{{{BASE},"caps":["later",{{"x":[1]}},"ebs",2]}}"#);
    assert!(NodeLease::parse(mixed.as_bytes()).unwrap().caps.ebs);
    for other in [
        r#""caps":"ebs""#,
        r#""caps":{"ebs":true}"#,
        r#""caps":true"#,
        r#""caps":["later"]"#,
    ] {
        let read = NodeLease::parse(format!("{{{BASE},{other}}}").as_bytes()).unwrap();
        assert!(!read.caps.ebs, "{other}");
    }
    let twice = format!(r#"{{{BASE},"caps":["ebs"],"caps":["ebs"]}}"#);
    assert!(NodeLease::parse(twice.as_bytes()).is_err());
}

// docs/specs/unlisted-indices AC-14
#[test]
fn a_route_node_names_its_check_alone_or_beside_ebs() {
    let mut lease = NodeLease::new("n1", "e1", "a", 5);
    lease.caps.stock_route = true;
    let text = written(&lease);
    assert!(text.ends_with(r#""caps":["stock_route"]}"#), "{text}");
    assert_eq!(NodeLease::parse(text.as_bytes()).unwrap(), lease);
    lease.caps.ebs = true;
    let text = written(&lease);
    assert!(text.ends_with(r#""caps":["ebs","stock_route"]}"#), "{text}");
    let read = NodeLease::parse(text.as_bytes()).unwrap();
    assert!(read.caps.ebs && read.caps.stock_route);
    assert!(
        !NodeLease::parse(format!(r#"{{{BASE},"caps":["ebs"]}}"#).as_bytes())
            .unwrap()
            .caps
            .stock_route
    );
}
