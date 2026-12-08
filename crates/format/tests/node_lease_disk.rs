//! A lease's `disk`: how full a holder's disk is, which steers new holder
//! picks (docs/specs/ebs-disk-weights/SPEC.md, AC-3).

// ARITH: sizes here are a lease's, far from overflow; an overflow panics
// the test in a debug build, which fails it.
#![allow(clippy::disallowed_methods, clippy::arithmetic_side_effects)]

use oss_format::{
    CopiesShort, DiskClass, MAX_LEASE_BYTES, NodeLease, decode_digest, encode_digest,
};

fn written(lease: &NodeLease) -> String {
    let mut buf = vec![0u8; MAX_LEASE_BYTES];
    let n = lease.write(&mut buf).unwrap();
    buf.truncate(n);
    String::from_utf8(buf).unwrap()
}

const BASE: &str = r#""node_id":"n","ephemeral_id":"e","address":"a""#;

// docs/specs/ebs-disk-weights AC-3
#[test]
fn an_ok_disk_is_written_as_before() {
    let plain = NodeLease::new("n1", "e1", "a", 5);
    assert_eq!(plain.disk, DiskClass::Ok);
    assert!(!written(&plain).contains("disk"), "{}", written(&plain));
    let read = NodeLease::parse(format!("{{{BASE}}}").as_bytes()).unwrap();
    assert_eq!(read.disk, DiskClass::Ok);
}

// docs/specs/ebs-disk-weights AC-3
#[test]
fn each_class_round_trips_before_copies_short_and_through_a_digest() {
    let mut leases = Vec::new();
    for (class, wire) in [
        (DiskClass::Low, 1),
        (DiskClass::High, 2),
        (DiskClass::Flood, 3),
    ] {
        let mut lease = NodeLease::new("n1", "e1", "a", 5);
        lease.disk = class;
        lease.copies_short = Some(CopiesShort {
            shards: 1,
            uuids: Vec::new(),
        });
        let text = written(&lease);
        assert!(
            text.ends_with(&format!(r#""disk":{wire},"copies_short":{{"shards":1}}}}"#)),
            "{text}"
        );
        assert_eq!(NodeLease::parse(text.as_bytes()).unwrap(), lease);
        leases.push(lease);
    }
    let mut buf = vec![0u8; 4 * MAX_LEASE_BYTES];
    let n = encode_digest(9, &leases, &mut buf).unwrap();
    assert_eq!(decode_digest(buf.get(..n).unwrap()).unwrap().leases, leases);
}

// docs/specs/ebs-disk-weights AC-3
#[test]
fn an_unknown_value_reads_as_high_and_a_repeat_is_refused() {
    for other in [
        r#""disk":4"#,
        r#""disk":-1"#,
        r#""disk":"full""#,
        r#""disk":{}"#,
        r#""disk":[1]"#,
    ] {
        let read = NodeLease::parse(format!("{{{BASE},{other}}}").as_bytes()).unwrap();
        assert_eq!(read.disk, DiskClass::High, "{other}");
    }
    let zero = NodeLease::parse(format!(r#"{{{BASE},"disk":0}}"#).as_bytes()).unwrap();
    assert_eq!(zero.disk, DiskClass::Ok);
    assert!(NodeLease::parse(format!(r#"{{{BASE},"disk":1,"disk":2}}"#).as_bytes()).is_err());
}

// docs/specs/ebs-disk-weights AC-3
#[test]
fn copies_short_is_cut_before_the_disk_class() {
    let mut lease = NodeLease::new("n1", "e1", "", 5);
    lease.disk = DiskClass::Flood;
    let base = written(&lease).len();
    // Room for the class, none for `,"copies_short":{"shards":9}` (28 bytes).
    lease.address = "x".repeat(MAX_LEASE_BYTES - base - 27);
    lease.copies_short = Some(CopiesShort {
        shards: 9,
        uuids: Vec::new(),
    });
    let text = written(&lease);
    assert!(text.len() <= MAX_LEASE_BYTES);
    assert!(text.ends_with(r#""disk":3}"#), "{text}");
    assert_eq!(
        NodeLease::parse(text.as_bytes()).unwrap().disk,
        DiskClass::Flood
    );
}

#[test]
fn classes_order_from_ok_to_flood() {
    assert!(DiskClass::Ok < DiskClass::Low);
    assert!(DiskClass::Low < DiskClass::High);
    assert!(DiskClass::High < DiskClass::Flood);
}
