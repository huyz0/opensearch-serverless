//! A lease's `quorum`: the node serves an open quorum log replica, so a
//! writer may pick it as a peer (docs/specs/ebs-quorum-writer W7).

#![allow(clippy::disallowed_methods)]

use oss_format::{CopiesShort, MAX_LEASE_BYTES, NodeLease, decode_digest, encode_digest};

fn written(lease: &NodeLease) -> String {
    let mut buf = vec![0u8; MAX_LEASE_BYTES];
    let n = lease.write(&mut buf).unwrap();
    buf.truncate(n);
    String::from_utf8(buf).unwrap()
}

const BASE: &str = r#""node_id":"n","ephemeral_id":"e","address":"a""#;

#[test]
fn a_node_without_a_replica_writes_its_lease_as_before() {
    let plain = NodeLease::new("n1", "e1", "a", 5);
    assert!(!plain.quorum);
    assert!(!written(&plain).contains("quorum"), "{}", written(&plain));
    let read = NodeLease::parse(format!("{{{BASE}}}").as_bytes()).unwrap();
    assert!(!read.quorum);
}

#[test]
fn the_flag_round_trips_before_copies_short_and_through_a_digest() {
    let mut lease = NodeLease::new("n1", "e1", "a", 5);
    lease.quorum = true;
    lease.copies_short = Some(CopiesShort {
        shards: 1,
        uuids: Vec::new(),
    });
    let text = written(&lease);
    assert!(
        text.ends_with(r#""quorum":true,"copies_short":{"shards":1}}"#),
        "{text}"
    );
    assert_eq!(NodeLease::parse(text.as_bytes()).unwrap(), lease);
    let mut buf = vec![0u8; 4 * MAX_LEASE_BYTES];
    let n = encode_digest(9, std::slice::from_ref(&lease), &mut buf).unwrap();
    assert_eq!(
        decode_digest(buf.get(..n).unwrap()).unwrap().leases,
        [lease]
    );
}

#[test]
fn only_true_counts_and_the_field_is_read_once() {
    for (value, quorum) in [
        ("true", true),
        ("false", false),
        ("1", false),
        (r#""yes""#, false),
        (r#"{"a":[1]}"#, false),
    ] {
        let text = format!(r#"{{{BASE},"quorum":{value}}}"#);
        let read = NodeLease::parse(text.as_bytes()).unwrap();
        assert_eq!(read.quorum, quorum, "{value}");
    }
    let twice = format!(r#"{{{BASE},"quorum":true,"quorum":true}}"#);
    assert!(NodeLease::parse(twice.as_bytes()).is_err());
}

#[test]
fn near_the_bound_copies_short_is_cut_first_then_the_flag() {
    let mut lease = NodeLease::new("n1", "e1", "a", 5);
    lease.quorum = true;
    // Exactly at the bound with the flag and without copies_short.
    let flag_only = written(&lease).len();
    lease
        .address
        .push_str(&"a".repeat(MAX_LEASE_BYTES - flag_only));
    assert_eq!(written(&lease).len(), MAX_LEASE_BYTES);
    lease.copies_short = Some(CopiesShort {
        shards: 1,
        uuids: Vec::new(),
    });
    let text = written(&lease);
    assert!(
        text.contains(r#""quorum":true"#) && !text.contains("copies_short"),
        "{text}"
    );
    // One byte more: the lease is still written, without the flag.
    lease.address.push('a');
    let text = written(&lease);
    assert!(!text.contains("quorum"), "{text}");
    assert!(text.len() <= MAX_LEASE_BYTES);
}
