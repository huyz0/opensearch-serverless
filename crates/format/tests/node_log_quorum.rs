//! Quorum log entries: the node-log layout at version 3 with no running
//! index (docs/specs/ebs-quorum-index/SPEC.md, AC-1 and AC-3).

// ARITH: ordinals and lengths here are fixture sizes; an overflow panics
// the test in a debug build, which fails it.
#![allow(clippy::arithmetic_side_effects)]

use oss_format::node_log_format::{
    QUORUM_VERSION, VERSION, decode, decode_quorum, encode, encode_fence, encode_quorum,
};
use oss_format::{
    EncodedWalRecord, FormatError, NodeLogEntry, OrdinalRange, ShardBatch, ShardKey, WalRecord,
};

fn records(n: usize) -> Vec<EncodedWalRecord> {
    (0..n)
        .map(|i| {
            WalRecord::index(format!("d{i}"), "{\"a\":1}", i as i64, 1, 1)
                .encode()
                .unwrap()
        })
        .collect()
}

/// A running index of `shards` shards, each holding `runs` runs.
fn prior(shards: u32, runs: u64) -> Vec<(ShardKey, Vec<OrdinalRange>)> {
    (0..shards)
        .map(|s| {
            let key = ShardKey::new(format!("u{s}"), s, Some("logs"));
            let runs = (0..runs)
                .map(|r| OrdinalRange {
                    from: r * 2,
                    to: r * 2,
                })
                .collect();
            (key, runs)
        })
        .collect()
}

#[test]
fn a_quorum_entry_has_the_same_bytes_whatever_the_log_held_before() {
    let shard = ShardKey::new("u1", 1, Some("logs"));
    let recs = records(3);
    let batches = [ShardBatch {
        shard: &shard,
        term: 1,
        records: &recs,
    }];
    let first = encode_quorum("n", 1, 0, 0, &batches).unwrap();
    let late = encode_quorum("n", 1, 1_000_000, 999_000, &batches).unwrap();
    assert_eq!(first.bytes.len(), late.bytes.len());
    // Only the ordinal and trim point differ: the header's size and the
    // whole body are the same bytes.
    assert_eq!(first.header.body_offset, late.header.body_offset);
    let body = first.header.body_offset as usize;
    assert_eq!(first.bytes[body..], late.bytes[body..]);
    assert_eq!(first.bytes[4], QUORUM_VERSION);
    assert!(first.header.index.is_empty());
    // The S3 log's entry at the same slot carries 1,000 shards' runs.
    let s3 = encode("n", 1, 1_000_000, 0, &batches, &prior(1_000, 4)).unwrap();
    assert_eq!(s3.bytes[4], VERSION);
    assert!(s3.bytes.len() > late.bytes.len() + 1_000 * 4 * 16);
}

#[test]
fn a_quorum_entry_reads_back_with_its_slices_and_no_index() {
    let (a, b) = (
        ShardKey::new("u1", 1, Some("logs")),
        ShardKey::new("u2", 0, None::<&str>),
    );
    let (ra, rb) = (records(2), records(5));
    let batches = [
        ShardBatch {
            shard: &a,
            term: 3,
            records: &ra,
        },
        ShardBatch {
            shard: &b,
            term: 4,
            records: &rb,
        },
    ];
    let encoded = encode_quorum("node-1", 7, 42, 40, &batches).unwrap();
    let header = decode_quorum(&encoded.bytes).unwrap();
    assert_eq!(header, encoded.header);
    assert_eq!(header.ordinal, 42);
    assert_eq!(header.trim_point, 40);
    assert_eq!(header.slices.len(), 2);
    assert_eq!(header.slices[1].records, 5);
    assert!(header.index.is_empty());
}

#[test]
fn each_log_refuses_the_others_entries() {
    let shard = ShardKey::new("u1", 1, Some("logs"));
    let recs = records(1);
    let batches = [ShardBatch {
        shard: &shard,
        term: 1,
        records: &recs,
    }];
    let quorum = encode_quorum("n", 1, 0, 0, &batches).unwrap();
    assert!(matches!(
        decode(&quorum.bytes),
        Err(FormatError::Unsupported { version: 3, .. })
    ));
    let s3 = encode("n", 1, 0, 0, &batches, &[]).unwrap();
    assert!(matches!(decode(&s3.bytes), Ok(NodeLogEntry::Records(_))));
    assert!(matches!(
        decode_quorum(&s3.bytes),
        Err(FormatError::Unsupported { version: 2, .. })
    ));
    let fence = encode_fence("n2", 3).unwrap();
    assert!(decode_quorum(&fence).is_err());
}

#[test]
fn a_truncated_or_corrupt_quorum_entry_is_refused() {
    let shard = ShardKey::new("u1", 1, Some("logs"));
    let recs = records(2);
    let batches = [ShardBatch {
        shard: &shard,
        term: 1,
        records: &recs,
    }];
    let entry = encode_quorum("n", 1, 5, 2, &batches).unwrap();
    let header_end = entry.header.body_offset as usize;
    for cut in [0, 3, 8, header_end - 1] {
        assert!(decode_quorum(&entry.bytes[..cut]).is_err(), "cut at {cut}");
    }
    // A header one byte longer than its fields leaves bytes over.
    let mut longer = entry.bytes[..header_end].to_vec();
    let len = i32::from_be_bytes(longer[5..9].try_into().unwrap()) + 1;
    longer[5..9].copy_from_slice(&len.to_be_bytes());
    longer.push(0);
    assert!(matches!(
        decode_quorum(&longer),
        Err(FormatError::Corrupt { .. })
    ));
    // A trim point past the ordinal.
    let mut bad = entry.bytes.clone();
    let trim_at = 9 + 2 + 1 + 8 + 8;
    bad[trim_at..trim_at + 8].copy_from_slice(&9i64.to_be_bytes());
    assert!(matches!(
        decode_quorum(&bad),
        Err(FormatError::Corrupt { .. })
    ));
}
