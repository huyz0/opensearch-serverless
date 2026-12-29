//! A lease's `copies_short`: the shards a writer holds back for want of
//! copies (docs/specs/ebs-settings/SPEC.md, AC-12).

// ARITH: sizes here are a lease's, far from overflow; an overflow panics
// the test in a debug build, which fails it.
#![allow(clippy::disallowed_methods, clippy::arithmetic_side_effects)]

use oss_format::{
    CopiesShort, FormatError, MAX_LEASE_BYTES, MAX_SHORT_UUIDS, NodeLease, decode_digest,
    encode_digest,
};

fn written(lease: &NodeLease) -> String {
    let mut buf = vec![0u8; MAX_LEASE_BYTES];
    let n = lease.write(&mut buf).unwrap();
    buf.truncate(n);
    String::from_utf8(buf).unwrap()
}

fn short(shards: u32, uuids: &[&str]) -> Option<CopiesShort> {
    Some(CopiesShort {
        shards,
        uuids: uuids.iter().map(|u| (*u).to_owned()).collect(),
    })
}

// docs/specs/ebs-settings AC-12
#[test]
fn a_lease_with_none_short_is_written_as_before() {
    let plain = NodeLease::new("n1", "e1", "a", 5);
    let mut zero = plain.clone();
    zero.copies_short = short(0, &["u1"]);
    assert_eq!(written(&zero), written(&plain));
    assert!(!written(&plain).contains("copies_short"));
    let read = NodeLease::parse(br#"{"node_id":"n","ephemeral_id":"e","address":"a","copies_short":{"shards":0,"uuids":["u"]}}"#).unwrap();
    assert_eq!(read.copies_short, None, "0 is none");
}

// docs/specs/ebs-settings AC-12
#[test]
fn the_field_round_trips_last_and_through_a_digest() {
    let mut lease = NodeLease::new("n1", "e1", "a", 5);
    lease.node_log = vec![oss_format::NodeLogEpoch {
        epoch: 1,
        trim: 2,
        landed: 3,
    }];
    lease.copies_short = short(3, &["u1", "u2"]);
    let text = written(&lease);
    assert!(
        text.ends_with(r#""landed":3}],"copies_short":{"shards":3,"uuids":["u1","u2"]}}"#),
        "{text}"
    );
    assert_eq!(NodeLease::parse(text.as_bytes()).unwrap(), lease);
    let mut unnamed = lease.clone();
    unnamed.copies_short = short(2, &[]);
    let text = written(&unnamed);
    assert!(text.ends_with(r#""copies_short":{"shards":2}}"#), "{text}");
    assert_eq!(NodeLease::parse(text.as_bytes()).unwrap(), unnamed);
    let mut buf = vec![0u8; 4 * MAX_LEASE_BYTES];
    let n = encode_digest(9, &[lease.clone(), unnamed.clone()], &mut buf).unwrap();
    let digest = decode_digest(buf.get(..n).unwrap()).unwrap();
    assert_eq!(digest.leases, vec![lease, unnamed]);
}

/// A lease whose address leaves `room` bytes under the bound before the field.
fn near_the_bound(room: usize) -> NodeLease {
    let mut lease = NodeLease::new("n1", "e1", "", 5);
    let base = written(&lease).len();
    lease.address = "x".repeat(MAX_LEASE_BYTES - base - room);
    assert_eq!(written(&lease).len(), MAX_LEASE_BYTES - room);
    lease
}

// docs/specs/ebs-settings AC-12
#[test]
fn a_field_that_does_not_fit_loses_its_uuids_then_itself() {
    let uuids: Vec<String> = (0..MAX_SHORT_UUIDS)
        .map(|i| format!("uuid-{i:018}"))
        .collect();
    let named = Some(CopiesShort {
        shards: 9,
        uuids: uuids.clone(),
    });
    // `,"copies_short":{"shards":9}` is 28 bytes.
    let mut room = near_the_bound(28);
    room.copies_short = named.clone();
    let text = written(&room);
    assert_eq!(text.len(), MAX_LEASE_BYTES);
    assert!(text.ends_with(r#""copies_short":{"shards":9}}"#), "{text}");
    let mut tight = near_the_bound(27);
    tight.copies_short = named.clone();
    let text = written(&tight);
    assert!(!text.contains("copies_short"), "{text}");
    tight.copies_short = None;
    assert_eq!(text, written(&tight), "as if none were short");
    let mut roomy = near_the_bound(400);
    roomy.copies_short = named;
    let back = NodeLease::parse(written(&roomy).as_bytes()).unwrap();
    assert_eq!(back.copies_short.unwrap().uuids, uuids);
    // A lease too long without the field is still refused.
    let mut long = NodeLease::new("n", "e", "a", 0);
    long.address = "x".repeat(MAX_LEASE_BYTES);
    long.copies_short = short(1, &["u"]);
    assert!(matches!(
        long.write(&mut vec![0u8; MAX_LEASE_BYTES]),
        Err(FormatError::TooLarge { .. })
    ));
}

// docs/specs/ebs-settings AC-12
#[test]
fn a_field_of_another_shape_reads_as_none_and_extra_uuids_dropped() {
    let base = r#""node_id":"n","ephemeral_id":"e","address":"a""#;
    for other in [
        r#""copies_short":1"#,
        r#""copies_short":[{"shards":1}]"#,
        r#""copies_short":{}"#,
        r#""copies_short":{"shards":-1}"#,
        r#""copies_short":{"shards":4294967296}"#,
        r#""copies_short":{"shards":"1"}"#,
        r#""copies_short":{"shards":1,"shards":2}"#,
        r#""copies_short":{"shards":1,"uuids":"u"}"#,
        r#""copies_short":{"shards":1,"uuids":[{"id":"u"}]}"#,
        r#""copies_short":{"shards":1,"uuids":[],"uuids":[]}"#,
    ] {
        let json = format!("{{{base},{other},\"zone\":\"z\"}}");
        let lease = NodeLease::parse(json.as_bytes()).unwrap_or_else(|e| panic!("{json}: {e}"));
        assert_eq!(
            (lease.copies_short.clone(), lease.zone()),
            (None, Some("z")),
            "{json}"
        );
    }
    for refused in [
        format!(r#"{{{base},"copies_short":{{"shards":1}},"copies_short":{{"shards":1}}}}"#),
        format!(r#"{{{base},"copies_short":{{"shards":1"#),
        format!(r#"{{{base},"copies_short":{{"shards":1,}}}}"#),
    ] {
        assert!(
            matches!(
                NodeLease::parse(refused.as_bytes()),
                Err(FormatError::Corrupt { .. } | FormatError::Truncated { .. })
            ),
            "{refused}"
        );
    }
    let many: Vec<String> = (0..12).map(|i| format!("\"u{i}\"")).collect();
    let json = format!(
        r#"{{{base},"copies_short":{{"later":[1],"shards":5,"uuids":[{}]}}}}"#,
        many.join(",")
    );
    let read = NodeLease::parse(json.as_bytes())
        .unwrap()
        .copies_short
        .unwrap();
    assert_eq!(read.shards, 5);
    let firsts: Vec<String> = (0..MAX_SHORT_UUIDS).map(|i| format!("u{i}")).collect();
    assert_eq!(read.uuids, firsts);
}

// docs/specs/ebs-settings AC-12
#[test]
fn a_full_lease_with_twenty_epochs_keeps_the_count_within_the_bound() {
    let mut lease = NodeLease::new(
        &"n".repeat(128),
        &"e".repeat(36),
        "255.255.255.255:65535",
        i64::MAX,
    );
    lease.set_roles(["data", "ingest", "search", "state"].map(str::to_owned));
    lease.name = Some("n".repeat(128));
    lease.version = Some("3.3.0-SNAPSHOT".to_owned());
    (lease.held, lease.cap, lease.in_use, lease.refused) = (i32::MAX, i32::MAX, i32::MAX, i32::MAX);
    lease.set_zone(Some("us-east-1a".to_owned()));
    lease.search_since = Some(i64::MAX);
    lease.set_ramp_permille(Some(1000));
    lease.node_log = (0..20)
        .map(|i| oss_format::NodeLogEpoch {
            epoch: 999_999 - i,
            trim: 9_999_999_999_999,
            landed: 9_999_999_999_999,
        })
        .collect();
    // Twenty epochs of 13-digit positions, the longest ids and every field.
    let without = written(&lease).len();
    let uuids: Vec<String> = (0..MAX_SHORT_UUIDS).map(|i| format!("{i:0>22}")).collect();
    lease.copies_short = Some(CopiesShort {
        shards: u32::MAX,
        uuids,
    });
    let text = written(&lease);
    assert!(text.len() <= MAX_LEASE_BYTES, "{}", text.len());
    let back = NodeLease::parse(text.as_bytes()).unwrap();
    assert_eq!(
        back.copies_short.map(|c| c.shards),
        Some(u32::MAX),
        "{without}"
    );
}
