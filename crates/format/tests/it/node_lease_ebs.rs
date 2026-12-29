//! A lease's `ebs`: what a node knows of indices on node disks, for health
//! (docs/specs/ebs-health AC-1).

// ARITH: sizes here are a lease's, far from overflow; an overflow panics
// the test in a debug build, which fails it.
#![allow(clippy::disallowed_methods, clippy::arithmetic_side_effects)]

use oss_format::{
    CopiesShort, EbsHealth, EbsNamed, MAX_EBS_UUIDS, MAX_LEASE_BYTES, NodeLease, decode_digest,
    encode_digest,
};

fn written(lease: &NodeLease) -> String {
    let mut buf = vec![0u8; MAX_LEASE_BYTES];
    let n = lease.write(&mut buf).unwrap();
    buf.truncate(n);
    String::from_utf8(buf).unwrap()
}

fn named(count: u32, uuids: &[&str]) -> Option<EbsNamed> {
    Some(EbsNamed {
        count,
        uuids: uuids.iter().map(|u| (*u).to_owned()).collect(),
    })
}

fn uuids(tag: &str) -> Vec<String> {
    (0..MAX_EBS_UUIDS)
        .map(|i| format!("{tag}-{i:018}"))
        .collect()
}

// docs/specs/ebs-health AC-1
#[test]
fn a_lease_with_nothing_set_is_written_as_before() {
    let plain = NodeLease::new("n1", "e1", "a", 5);
    let mut zero = plain.clone();
    zero.ebs.lost = named(0, &["u"]);
    zero.ebs.held = named(0, &[]);
    assert_eq!(written(&zero), written(&plain));
    assert!(!written(&plain).contains("ebs"));
}

// docs/specs/ebs-health AC-1
#[test]
fn the_field_round_trips_after_copies_short_and_through_a_digest() {
    let mut lease = NodeLease::new("n1", "e1", "a", 5);
    lease.copies_short = Some(CopiesShort {
        shards: 1,
        uuids: vec!["s".into()],
    });
    lease.ebs = EbsHealth {
        lost: named(2, &["u1"]),
        waiting: named(3, &["u2", "u3"]),
        held: named(4, &[]),
        degraded: true,
    };
    let text = written(&lease);
    assert!(
        text.ends_with(
            r#""copies_short":{"shards":1,"uuids":["s"]},"ebs":{"lost":{"shards":2,"uuids":["u1"]},"waiting":{"shards":3,"uuids":["u2","u3"]},"held":{"indices":4},"degraded":true}}"#
        ),
        "{text}"
    );
    assert_eq!(NodeLease::parse(text.as_bytes()).unwrap(), lease);
    let mut buf = vec![0u8; 4 * MAX_LEASE_BYTES];
    let n = encode_digest(9, std::slice::from_ref(&lease), &mut buf).unwrap();
    assert_eq!(
        decode_digest(buf.get(..n).unwrap()).unwrap().leases,
        vec![lease.clone()]
    );
    let mut flag = NodeLease::new("n1", "e1", "a", 5);
    flag.ebs.degraded = true;
    assert!(written(&flag).ends_with(r#","ebs":{"degraded":true}}"#));
}

/// A lease whose address leaves `room` bytes under the bound.
fn near_the_bound(room: usize) -> NodeLease {
    let mut lease = NodeLease::new("n1", "e1", "", 5);
    let base = written(&lease).len();
    lease.address = "x".repeat(MAX_LEASE_BYTES - base - room);
    lease
}

fn full() -> EbsHealth {
    EbsHealth {
        lost: Some(EbsNamed {
            count: 1,
            uuids: uuids("lost"),
        }),
        waiting: Some(EbsNamed {
            count: 2,
            uuids: uuids("wait"),
        }),
        held: Some(EbsNamed {
            count: 3,
            uuids: uuids("held"),
        }),
        degraded: true,
    }
}

// docs/specs/ebs-health AC-1
#[test]
fn what_does_not_fit_is_cut_in_order_and_lost_stays() {
    let ebs = full();
    let cuts = ebs.cuts();
    let sizes: Vec<usize> = cuts
        .iter()
        .map(|e| {
            let mut l = NodeLease::new("n1", "e1", "", 5);
            l.ebs = e.clone();
            written(&l).len()
        })
        .collect();
    let plain = written(&NodeLease::new("n1", "e1", "", 5)).len();
    // Each step of room just short of a cut's size leaves the next cut.
    for (i, want) in cuts.iter().enumerate().skip(1) {
        let mut lease = near_the_bound(sizes[i - 1] - plain - 1);
        lease.ebs = ebs.clone();
        let back = NodeLease::parse(written(&lease).as_bytes()).unwrap();
        assert_eq!(&back.ebs, want, "cut {i}");
    }
    let last = &cuts[4];
    assert_eq!(last.lost, ebs.lost, "lost keeps its uuids");
    assert!(last.degraded && last.waiting.is_none() && last.held.is_none());
    // copies_short goes only after every ebs cut.
    let mut both = near_the_bound(sizes[4] - plain);
    both.ebs = ebs.clone();
    both.copies_short = Some(CopiesShort {
        shards: 5,
        uuids: vec!["c".into()],
    });
    let back = NodeLease::parse(written(&both).as_bytes()).unwrap();
    assert_eq!(&back.ebs, last);
    assert_eq!(back.copies_short, None, "cut after the ebs parts");
}

// docs/specs/ebs-health AC-1
#[test]
fn a_lease_that_fits_without_the_field_always_fits() {
    let ebs = full();
    let cut = ebs.cuts()[4].last_cuts();
    let plain = written(&NodeLease::new("n1", "e1", "", 5)).len();
    let bare = {
        let mut l = NodeLease::new("n1", "e1", "", 5);
        l.ebs = cut[0].clone();
        written(&l).len()
    };
    assert!(cut[0].degraded && cut[0].lost.as_ref().unwrap().uuids.is_empty());
    // Room for lost without its uuids, then for nothing at all.
    for (room, want) in [(bare - plain, cut[0].clone()), (0, EbsHealth::default())] {
        let mut lease = near_the_bound(room);
        lease.ebs = ebs.clone();
        lease.quorum = true;
        lease.copies_short = Some(CopiesShort {
            shards: 5,
            uuids: vec!["c".into()],
        });
        let mut buf = vec![0u8; MAX_LEASE_BYTES];
        let n = lease.write(&mut buf).expect("fits");
        let back = NodeLease::parse(&buf[..n]).unwrap();
        assert_eq!(back.ebs, want, "room {room}");
    }
}

// docs/specs/ebs-health AC-1
#[test]
fn a_field_of_another_shape_reads_as_none_and_too_many_uuids_name_none() {
    let base = r#""node_id":"n","ephemeral_id":"e","address":"a""#;
    for other in [
        r#""ebs":1"#,
        r#""ebs":[{"degraded":true}]"#,
        r#""ebs":{"lost":{}}"#,
        r#""ebs":{"lost":{"shards":-1}}"#,
        r#""ebs":{"lost":{"shards":1,"uuids":"u"}}"#,
        r#""ebs":{"lost":{"shards":1},"lost":{"shards":2}}"#,
        r#""ebs":{"held":{"shards":1}}"#,
    ] {
        let lease = NodeLease::parse(format!("{{{base},{other}}}").as_bytes()).unwrap();
        assert_eq!(lease.ebs, EbsHealth::default(), "{other}");
    }
    let many: Vec<String> = (0..12).map(|i| format!("\"u{i}\"")).collect();
    let text = format!(
        r#"{{{base},"ebs":{{"held":{{"indices":12,"uuids":[{}]}},"degraded":false,"new":{{}}}}}}"#,
        many.join(",")
    );
    let lease = NodeLease::parse(text.as_bytes()).unwrap();
    let held = lease.ebs.held.unwrap();
    assert_eq!(
        (held.count, held.uuids.len()),
        (12, 0),
        "too many: none named"
    );
    assert!(!lease.ebs.degraded);
    assert!(NodeLease::parse(format!("{{{base},\"ebs\":{{").as_bytes()).is_err());
}
