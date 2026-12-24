//! Ported from `RetentionLeaseTests` and `RetentionLeasesTests`, plus the
//! transport bytes stock OpenSearch 3.10.0 writes
//! (`tests/fixtures/seqno/retention-leases.java.txt`).

// ARITH: test offsets are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

const JAVA: &str = include_str!("../../tests/fixtures/seqno/retention-leases.java.txt");

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2).unwrap(), 16).unwrap())
        .collect()
}

fn lease(id: &str, seq: i64, ts: i64, source: &str) -> RetentionLease {
    RetentionLease::new(id, seq, ts, source).unwrap()
}

fn encode(leases: &RetentionLeases) -> Vec<u8> {
    let mut buf = Vec::new();
    leases.write(&mut Output::new(&mut buf, 1 << 20)).unwrap();
    buf
}

#[test]
fn java_written_leases_read_back_and_write_the_same_bytes() {
    let expected = [
        ("empty", RetentionLeases::default()),
        (
            "one",
            RetentionLeases::new(
                3,
                7,
                vec![lease(
                    "peer_recovery/node-1",
                    42,
                    1_700_000_000_123,
                    "peer recovery",
                )],
            )
            .unwrap(),
        ),
        (
            "many",
            RetentionLeases::new(
                i64::MAX,
                300,
                vec![
                    lease("ccr-\u{e9}\u{20ac}", 0, 0, "ccr"),
                    lease("peer_recovery/n2", 9_000_000_000, i64::MAX, "peer recovery"),
                    lease("big", i64::MAX, 5, "x"),
                ],
            )
            .unwrap(),
        ),
    ];
    let lines: Vec<&str> = JAVA.lines().collect();
    assert_eq!(lines.len(), expected.len());
    for ((name, want), line) in expected.iter().zip(lines) {
        let (n, h) = line.split_once(' ').unwrap();
        assert_eq!(n, *name);
        let bytes = hex(h);
        let mut i = Input::new(&bytes);
        let got = RetentionLeases::read(&mut i).unwrap();
        i.finish("leases").unwrap();
        assert_eq!(&got, want, "{name}");
        assert_eq!(got.leases(), want.leases(), "{name}: order");
        assert_eq!(encode(want), bytes, "{name}");
    }
}

#[test]
fn a_lease_refuses_what_java_refuses() {
    assert!(
        RetentionLease::new("", 0, 0, "s")
            .unwrap_err()
            .contains("ID")
    );
    assert!(
        RetentionLease::new("i", -1, 0, "s")
            .unwrap_err()
            .contains("sequence")
    );
    assert!(
        RetentionLease::new("i", 0, -1, "s")
            .unwrap_err()
            .contains("timestamp")
    );
    assert!(
        RetentionLease::new("i", 0, 0, "")
            .unwrap_err()
            .contains("source")
    );
    let l = lease("i", 3, 2, "s");
    assert_eq!(
        (l.id(), l.retaining_seq_no(), l.timestamp(), l.source()),
        ("i", 3, 2, "s")
    );
}

#[test]
fn leases_refuse_a_bad_term_version_or_repeated_id() {
    assert!(
        RetentionLeases::new(0, 0, vec![])
            .unwrap_err()
            .contains("primary term")
    );
    assert!(
        RetentionLeases::new(1, -1, vec![])
            .unwrap_err()
            .contains("version")
    );
    let twice = vec![
        lease("a", 0, 0, "s"),
        lease("b", 0, 0, "s"),
        lease("a", 1, 1, "t"),
    ];
    assert!(
        RetentionLeases::new(1, 0, twice.clone())
            .unwrap_err()
            .contains("duplicate retention lease ID [a]")
    );
    let bytes = encode(&RetentionLeases {
        primary_term: 1,
        version: 0,
        leases: twice,
    });
    assert!(RetentionLeases::read(&mut Input::new(&bytes)).is_err());
}

#[test]
fn supersedes_by_term_then_version() {
    let l = RetentionLeases::new(5, 3, vec![]).unwrap();
    assert!(l.supersedes(4, 100));
    assert!(l.supersedes(5, 2));
    assert!(!l.supersedes(5, 3));
    assert!(!l.supersedes(5, 4));
    assert!(!l.supersedes(6, 0));
    assert_eq!((l.primary_term(), l.version()), (5, 3));
}

#[test]
fn leases_keep_their_order_and_compare_regardless_of_it() {
    let a = lease("a", 0, 0, "s");
    let b = lease("b", 1, 0, "s");
    let ab = RetentionLeases::new(1, 1, vec![a.clone(), b.clone()]).unwrap();
    let ba = RetentionLeases::new(1, 1, vec![b.clone(), a.clone()]).unwrap();
    assert_eq!(ab.leases(), [a.clone(), b.clone()]);
    assert_eq!(ab, ba);
    assert!(ab.contains("a") && !ab.contains("c"));
    assert_eq!(ab.get("b"), Some(&b));
    assert_ne!(
        ab,
        RetentionLeases::new(1, 2, vec![a.clone(), b.clone()]).unwrap()
    );
    assert_ne!(ab, RetentionLeases::new(2, 1, vec![a.clone(), b]).unwrap());
    assert_ne!(ab, RetentionLeases::new(1, 1, vec![a.clone()]).unwrap());
    assert_ne!(
        ab,
        RetentionLeases::new(1, 1, vec![a, lease("b", 2, 0, "s")]).unwrap()
    );
}

#[test]
fn a_count_the_bytes_cannot_hold_is_refused() {
    let bytes = [1u8, 0, 100];
    assert!(RetentionLeases::read(&mut Input::new(&bytes)).is_err());
}
