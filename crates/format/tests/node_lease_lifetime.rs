//! A lease's `lifetime_millis`: the lifetime its writer stamped, so a peer
//! reads when it was last renewed (docs/specs/host-loss-writes/SPEC.md,
//! AC-6).

// ARITH: sizes here are a lease's, far from overflow; an overflow panics
// the test in a debug build, which fails it.
#![allow(clippy::disallowed_methods, clippy::arithmetic_side_effects)]

use std::path::PathBuf;

use oss_format::{MAX_LEASE_BYTES, NodeLease, decode_digest, encode_digest};

fn fixture(name: &str) -> Vec<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/node-leases")
        .join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("fixture {}: {e}", path.display()))
        .lines()
        .map(str::to_owned)
        .collect()
}

fn written(lease: &NodeLease) -> String {
    let mut buf = vec![0u8; MAX_LEASE_BYTES];
    let n = lease.write(&mut buf).unwrap();
    buf.truncate(n);
    String::from_utf8(buf).unwrap()
}

const BASE: &str = r#""node_id":"n","ephemeral_id":"e","address":"a","expires_at_millis":100000"#;

// docs/specs/host-loss-writes AC-6
#[test]
fn a_lease_without_a_lifetime_writes_as_before_and_reads_renewal_from_the_readers_ttl() {
    let plain = NodeLease::new("n1", "e1", "a", 5);
    assert_eq!(
        written(&plain),
        r#"{"node_id":"n1","ephemeral_id":"e1","address":"a","roles":[],"expires_at_millis":5}"#
    );
    let read = NodeLease::parse(format!("{{{BASE}}}").as_bytes()).unwrap();
    assert_eq!(read.lifetime_millis, None);
    assert_eq!(read.renewed_at_millis(60_000), 40_000);
}

// docs/specs/host-loss-writes AC-6
#[test]
fn a_stamped_lifetime_round_trips_through_a_digest_and_decides_the_renewal_time() {
    let mut lease = NodeLease::new("n1", "e1", "a", 400_000);
    lease.lifetime_millis = Some(300_000);
    let text = written(&lease);
    assert!(
        text.ends_with(r#""expires_at_millis":400000,"lifetime_millis":300000}"#),
        "{text}"
    );
    let read = NodeLease::parse(text.as_bytes()).unwrap();
    assert_eq!(read, lease);
    assert_eq!(
        read.renewed_at_millis(60_000),
        100_000,
        "not the reader's ttl"
    );
    let mut buf = vec![0u8; 2 * MAX_LEASE_BYTES];
    let n = encode_digest(9, std::slice::from_ref(&lease), &mut buf).unwrap();
    assert_eq!(
        decode_digest(buf.get(..n).unwrap()).unwrap().leases,
        [lease]
    );
}

// docs/specs/host-loss-writes AC-6
#[test]
fn a_lifetime_that_is_not_a_positive_number_reads_as_not_said_and_a_repeat_is_refused() {
    for other in [
        r#""lifetime_millis":0"#,
        r#""lifetime_millis":-1"#,
        r#""lifetime_millis":"60000""#,
        r#""lifetime_millis":1.5"#,
        r#""lifetime_millis":null"#,
        r#""lifetime_millis":[60000]"#,
        r#""lifetime_millis":{"a":1}"#,
    ] {
        let read = NodeLease::parse(format!("{{{BASE},{other}}}").as_bytes()).unwrap();
        assert_eq!(read.lifetime_millis, None, "{other}");
    }
    let one = NodeLease::parse(format!(r#"{{{BASE},"lifetime_millis":1}}"#).as_bytes());
    assert_eq!(one.unwrap().lifetime_millis, Some(1));
    let twice = format!(r#"{{{BASE},"lifetime_millis":1,"lifetime_millis":1}}"#);
    assert!(NodeLease::parse(twice.as_bytes()).is_err());
}

// docs/specs/host-loss-writes AC-6
#[test]
fn the_java_reads_every_newer_lease_and_keeps_its_expiry() {
    let cases = fixture("newer.txt");
    let java = fixture("newer-parsed.txt");
    assert_eq!(cases.len(), java.len());
    for (i, (case, java)) in cases.iter().zip(&java).enumerate() {
        assert_ne!(java, "refused", "{case}");
        let rust = NodeLease::parse(case.as_bytes()).unwrap();
        // The second line also carries fields only the EBS-mode build keeps,
        // so only the first is written back byte for byte here.
        if i == 0 {
            assert_eq!(written(&rust), *case, "the Rust writes this as it stands");
        }
        if i < 2 {
            assert!(rust.lifetime_millis.is_some(), "{case}");
        }
        let as_java = NodeLease::parse(java.as_bytes()).unwrap();
        assert_eq!(as_java.lifetime_millis, None);
        assert_eq!(as_java.expires_at_millis, rust.expires_at_millis);
        assert_eq!(as_java.node_id, rust.node_id);
        assert_eq!(as_java.zone(), rust.zone());
    }
}
