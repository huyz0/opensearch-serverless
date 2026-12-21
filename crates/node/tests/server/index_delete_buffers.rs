//! docs/specs/index-delete: what a delete reserves (AC-12: its buffers start
//! small and grow only when a record does not fit) and a restore's removal.

use std::sync::Arc;

use std::borrow::Cow;

use oss_blob::{BlobStore, S3Op};
use oss_format::{AliasRecord, IndexRecord, PitFile, PitShard, PointInTime};
use oss_meta::{PointInTimeStore, Target};
use oss_node::index_delete::NoSnapshots;

use crate::index_delete::{
    BUF, NOW, blob, create, delete, descriptor_gone, descriptors, present, requests, rig,
    rig_pooled,
};

/// The largest register a node reads, as it builds the service.
const MAX_BUF: usize = 16 << 20;

#[test]
fn a_delete_fits_a_request_pool_smaller_than_six_largest_registers() {
    // The test pool holds 16 MiB: six buffers of the largest register would
    // be 96 MiB, refused before anything is read.
    let r = rig_pooled(|_| Arc::new(NoSnapshots), None, (MAX_BUF, 16 << 20));
    create(&r, "logs", "u1", 1);
    let before = requests(&r);
    let reply = delete(&r, "/logs");
    assert_eq!(reply.status, 200, "{}", reply.text());
    let spent = requests(&r) - before;
    assert!(descriptor_gone(&r, "logs"));
    let small = rig();
    create(&small, "logs", "u1", 1);
    let plain = requests(&small);
    assert_eq!(delete(&small, "/logs").status, 200);
    assert_eq!(
        spent,
        requests(&small) - plain,
        "a small record costs no request more"
    );
}

#[test]
fn a_descriptor_larger_than_the_first_buffer_still_deletes_for_one_read_more() {
    let r = rig_pooled(|_| Arc::new(NoSnapshots), None, (MAX_BUF, 16 << 20));
    let mapping = format!(
        "{{\"properties\":{{\"f\":{{\"type\":\"keyword\",\"meta\":{{\"pad\":\"{}\"}}}}}}}}",
        "x".repeat(200 << 10)
    );
    let mut record = IndexRecord::new("big", "u1", 1);
    record.mapping = Some(mapping.into());
    descriptors(&r)
        .create(&record, 1, &mut vec![0u8; 1 << 20])
        .expect("created");
    create(&r, "logs", "u1", 1);
    let (before, gets) = (requests(&r), r.store.meter().count(S3Op::Get));
    assert_eq!(delete(&r, "/logs").status, 200);
    let small = requests(&r) - before;
    let small_gets = r.store.meter().count(S3Op::Get) - gets;
    let gets = r.store.meter().count(S3Op::Get);
    let all = requests(&r);
    let reply = delete(&r, "/big");
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        (requests(&r) - all, r.store.meter().count(S3Op::Get) - gets),
        (small + 1, small_gets + 1),
        "the descriptor read again, at a larger buffer"
    );
    assert!(descriptor_gone(&r, "big"));
}

#[test]
fn an_alias_larger_than_the_first_buffer_still_lets_go_of_a_deleted_member() {
    let r = rig_pooled(|_| Arc::new(NoSnapshots), None, (MAX_BUF, 16 << 20));
    // ALLOC: test only; about 120 KiB of member names.
    let others: Vec<String> = (0..4000).map(|i| format!("other-index-{i:08}")).collect();
    let mut members: Vec<&str> = vec!["logs"];
    members.extend(others.iter().map(String::as_str));
    let d = descriptors(&r);
    d.create_alias(
        &AliasRecord::new("wide", &members),
        1,
        &mut vec![0u8; 1 << 20],
    )
    .expect("alias");
    let mut record = IndexRecord::new("logs", "u1", 1);
    record.aliased_by = vec![Cow::Borrowed("wide")];
    d.create(&record, 1, &mut vec![0u8; BUF]).expect("index");
    let reply = delete(&r, "/logs");
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(descriptor_gone(&r, "logs"));
    let mut buf = vec![0u8; 1 << 20];
    let Target::Alias(alias) = d.resolve("wide", &mut buf).expect("read").target else {
        panic!("the alias is gone");
    };
    assert!(
        !alias.indices.iter().any(|i| i == "logs"),
        "the deleted member is let go"
    );
    assert_eq!(alias.indices.len(), others.len());
}

#[test]
fn a_point_in_time_larger_than_the_first_buffer_pins_only_its_own_shards() {
    let r = rig_pooled(|_| Arc::new(NoSnapshots), None, (MAX_BUF, 16 << 20));
    create(&r, "logs", "u1", 2);
    let (b0, b1) = (blob(&r, "logs", "u1", 0), blob(&r, "logs", "u1", 1));
    let pits = PointInTimeStore::new(r.store.clone() as Arc<dyn BlobStore>, "", Arc::new(|| NOW))
        .expect("pits");
    let files = (0..2000)
        .map(|i| PitFile {
            name: format!("_{i:08}.cfs"),
            location: format!("segments/logs#u1#0/_{i:08}.cfs"),
            length: Some(1),
        })
        .collect();
    let view = PointInTime {
        id: "AAAAAAAAAAAAAAAAAAAAAA".to_owned(),
        index: "logs".to_owned(),
        index_uuid: Some("u1".to_owned()),
        expires_at_millis: NOW + 600_000,
        capturing: false,
        shards: vec![PitShard {
            shard: 0,
            term: 1,
            files,
        }],
    };
    pits.create(&view, &mut vec![0u8; 1 << 20]).expect("pit");
    assert_eq!(delete(&r, "/logs").status, 200);
    assert!(present(&r, &b0), "pinned shard kept");
    // Read at 64 KiB the view stood in as one pinning every shard.
    assert!(!present(&r, &b1), "unpinned shard purged");
}

/// A pool that holds what the server holds for a request and six 64 KiB
/// buffers (about 864 KiB in all), and not their first growth.
const TIGHT_POOL: usize = 1280 << 10;

/// A descriptor of `name` with about 200 KiB of mapping.
fn big_descriptor(r: &crate::index_delete::Rig, name: &str) {
    let mapping = format!(
        "{{\"properties\":{{\"f\":{{\"type\":\"keyword\",\"meta\":{{\"pad\":\"{}\"}}}}}}}}",
        "x".repeat(200 << 10)
    );
    let mut record = IndexRecord::new(name, "u1", 1);
    record.mapping = Some(mapping.into());
    descriptors(r)
        .create(&record, 1, &mut vec![0u8; 1 << 20])
        .expect("created");
}

#[test]
fn a_growth_the_pool_refuses_before_the_delete_answers_429_and_deletes_nothing() {
    let r = rig_pooled(|_| Arc::new(NoSnapshots), None, (MAX_BUF, TIGHT_POOL));
    big_descriptor(&r, "big");
    let reply = delete(&r, "/big");
    assert_eq!(reply.status, 429, "{}", reply.text());
    assert!(
        reply.text().contains("circuit_breaking_exception"),
        "{}",
        reply.text()
    );
    let kept = descriptors(&r)
        .get("big", &mut vec![0u8; 1 << 20])
        .expect("read")
        .is_some();
    assert!(kept, "nothing deleted");
}

#[test]
fn a_growth_the_pool_refuses_after_the_delete_leaves_the_alias_and_still_answers_200() {
    let r = rig_pooled(|_| Arc::new(NoSnapshots), None, (MAX_BUF, TIGHT_POOL));
    // ALLOC: test only; about 120 KiB of member names.
    let others: Vec<String> = (0..4000).map(|i| format!("other-index-{i:08}")).collect();
    let mut members: Vec<&str> = vec!["logs"];
    members.extend(others.iter().map(String::as_str));
    let d = descriptors(&r);
    d.create_alias(
        &AliasRecord::new("wide", &members),
        1,
        &mut vec![0u8; 1 << 20],
    )
    .expect("alias");
    let mut record = IndexRecord::new("logs", "u1", 1);
    record.aliased_by = vec![Cow::Borrowed("wide")];
    d.create(&record, 1, &mut vec![0u8; BUF]).expect("index");
    let b0 = blob(&r, "logs", "u1", 0);
    let reply = delete(&r, "/logs");
    // The descriptor is gone: a retry would answer 404, so this is the answer.
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(descriptor_gone(&r, "logs"));
    // The alias keeps naming the deleted index, as one that kept changing
    // does; a search through it says the index is gone.
    let mut buf = vec![0u8; 1 << 20];
    let Target::Alias(alias) = d.resolve("wide", &mut buf).expect("read").target else {
        panic!("the alias is gone");
    };
    assert!(alias.indices.iter().any(|i| i == "logs"));
    assert!(!present(&r, &b0), "the purge still ran");
}

#[test]
fn a_removal_reserves_what_it_holds() {
    let r = rig();
    assert_eq!(r.service.remove_bytes(), 6 * BUF);
}

#[test]
fn a_removal_deletes_only_the_incarnation_it_names() {
    let r = rig();
    create(&r, "logs", "u1", 1);
    assert!(!r.service.remove("logs", "other").expect("removed"));
    assert!(!descriptor_gone(&r, "logs"), "another incarnation stays");
    assert!(r.service.remove("logs", "u1").expect("removed"));
    assert!(descriptor_gone(&r, "logs"));
}
