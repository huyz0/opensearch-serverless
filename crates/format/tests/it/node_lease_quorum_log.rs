//! A lease's `quorum_log`: the node may hold quorum log epochs in its log
//! ensemble register, so its dead lease must stay findable
//! (docs/specs/ebs-quorum-upkeep U3).

#![allow(clippy::disallowed_methods)]

use oss_format::{
    CopiesShort, MAX_LEASE_BYTES, NodeLease, NodeLogEpoch, decode_digest, encode_digest,
};

fn written(lease: &NodeLease) -> String {
    let mut buf = vec![0u8; MAX_LEASE_BYTES];
    let n = lease.write(&mut buf).unwrap();
    buf.truncate(n);
    String::from_utf8(buf).unwrap()
}

const BASE: &str = r#""node_id":"n","ephemeral_id":"e","address":"a""#;

#[test]
fn a_lease_without_the_marker_is_written_as_before_and_names_no_epochs() {
    let plain = NodeLease::new("n1", "e1", "a", 5);
    assert!(!written(&plain).contains("quorum_log"));
    assert!(!plain.names_epochs());
    let mut s3 = plain.clone();
    s3.node_log = vec![NodeLogEpoch {
        epoch: 1,
        trim: 0,
        landed: 0,
    }];
    assert!(s3.names_epochs());
    let mut marked = plain;
    marked.quorum_log = true;
    assert!(marked.names_epochs());
}

#[test]
fn the_marker_round_trips_before_the_quorum_flag_and_through_a_digest() {
    let mut lease = NodeLease::new("n1", "e1", "a", 5);
    lease.quorum_log = true;
    lease.quorum = true;
    let text = written(&lease);
    assert!(
        text.ends_with(r#""quorum_log":true,"quorum":true}"#),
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
fn only_true_counts_and_the_marker_is_read_once() {
    for (value, set) in [
        ("true", true),
        ("false", false),
        ("1", false),
        ("[]", false),
    ] {
        let text = format!(r#"{{{BASE},"quorum_log":{value}}}"#);
        let read = NodeLease::parse(text.as_bytes()).unwrap();
        assert_eq!(read.quorum_log, set, "{value}");
        assert!(!read.quorum, "{value}");
    }
    let twice = format!(r#"{{{BASE},"quorum_log":true,"quorum_log":true}}"#);
    assert!(NodeLease::parse(twice.as_bytes()).is_err());
}

#[test]
fn near_the_bound_the_marker_is_never_cut() {
    let mut lease = NodeLease::new("n1", "e1", "a", 5);
    lease.quorum_log = true;
    lease.quorum = true;
    lease.copies_short = Some(CopiesShort {
        shards: 1,
        uuids: Vec::new(),
    });
    let fits = written(&lease).len();
    // Room for the marker only: copies_short and the quorum flag are cut.
    let room = MAX_LEASE_BYTES - fits
        + r#","copies_short":{"shards":1}"#.len()
        + r#","quorum":true"#.len();
    lease.address.push_str(&"a".repeat(room));
    let text = written(&lease);
    assert!(text.contains(r#""quorum_log":true"#), "{text}");
    assert!(
        !text.contains("copies_short") && !text.contains(r#""quorum":"#),
        "{text}"
    );
    // One byte more: the lease does not fit at all, never without the marker.
    lease.address.push('a');
    let mut buf = vec![0u8; MAX_LEASE_BYTES];
    assert!(lease.write(&mut buf).is_err());
}
