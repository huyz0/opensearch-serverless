//! A lease's `drain`: how far a draining holder's evacuation is
//! (docs/specs/ebs-open-items/SPEC.md, AC-2).

// ARITH: sizes here are a lease's, far from overflow; an overflow panics
// the test in a debug build, which fails it.
#![allow(clippy::disallowed_methods, clippy::arithmetic_side_effects)]

use oss_format::{
    CopiesShort, DiskClass, DrainPhase, MAX_LEASE_BYTES, NodeLease, decode_digest, encode_digest,
};

fn written(lease: &NodeLease) -> String {
    let mut buf = vec![0u8; MAX_LEASE_BYTES];
    let n = lease.write(&mut buf).unwrap();
    buf.truncate(n);
    String::from_utf8(buf).unwrap()
}

const BASE: &str = r#""node_id":"n","ephemeral_id":"e","address":"a""#;

// docs/specs/ebs-open-items AC-2
#[test]
fn a_node_not_draining_writes_its_lease_as_before_and_reads_as_not_draining() {
    let plain = NodeLease::new("n1", "e1", "a", 5);
    assert_eq!(plain.drain, None);
    assert_eq!(
        written(&plain),
        r#"{"node_id":"n1","ephemeral_id":"e1","address":"a","roles":[],"expires_at_millis":5}"#
    );
    let read = NodeLease::parse(format!("{{{BASE}}}").as_bytes()).unwrap();
    assert_eq!(read.drain, None);
}

// docs/specs/ebs-open-items AC-2
#[test]
fn each_phase_round_trips_after_the_disk_before_copies_short_and_through_a_digest() {
    let mut leases = Vec::new();
    for phase in [DrainPhase::Evacuating, DrainPhase::Drained] {
        let mut lease = NodeLease::new("n1", "e1", "a", 5);
        lease.disk = DiskClass::Low;
        lease.drain = Some(phase);
        lease.copies_short = Some(CopiesShort {
            shards: 1,
            uuids: Vec::new(),
        });
        let text = written(&lease);
        let want = format!(
            r#""disk":1,"drain":"{}","copies_short":{{"shards":1}}}}"#,
            phase.as_str()
        );
        assert!(text.ends_with(&want), "{text}");
        assert_eq!(NodeLease::parse(text.as_bytes()).unwrap(), lease);
        leases.push(lease);
    }
    let mut buf = vec![0u8; 4 * MAX_LEASE_BYTES];
    let n = encode_digest(9, &leases, &mut buf).unwrap();
    assert_eq!(decode_digest(buf.get(..n).unwrap()).unwrap().leases, leases);
}

// docs/specs/ebs-open-items AC-2
#[test]
fn an_unknown_value_reads_as_evacuating_and_a_repeat_is_refused() {
    for other in [
        r#""drain":"leaving""#,
        r#""drain":1"#,
        r#""drain":true"#,
        r#""drain":{"a":1}"#,
        r#""drain":["drained"]"#,
    ] {
        let read = NodeLease::parse(format!("{{{BASE},{other}}}").as_bytes()).unwrap();
        assert_eq!(read.drain, Some(DrainPhase::Evacuating), "{other}");
    }
    let drained = NodeLease::parse(format!(r#"{{{BASE},"drain":"drained"}}"#).as_bytes());
    assert_eq!(drained.unwrap().drain, Some(DrainPhase::Drained));
    let twice = format!(r#"{{{BASE},"drain":"drained","drain":"drained"}}"#);
    assert!(NodeLease::parse(twice.as_bytes()).is_err());
}

// docs/specs/ebs-open-items AC-2
#[test]
fn copies_short_is_cut_before_the_drain_phase() {
    let mut lease = NodeLease::new("n1", "e1", "", 5);
    lease.drain = Some(DrainPhase::Drained);
    let base = written(&lease).len();
    // Room for the phase, none for `,"copies_short":{"shards":9}` (28 bytes).
    lease.address = "x".repeat(MAX_LEASE_BYTES - base - 27);
    lease.copies_short = Some(CopiesShort {
        shards: 9,
        uuids: Vec::new(),
    });
    let text = written(&lease);
    assert!(text.len() <= MAX_LEASE_BYTES);
    assert!(text.ends_with(r#""drain":"drained"}"#), "{text}");
}
