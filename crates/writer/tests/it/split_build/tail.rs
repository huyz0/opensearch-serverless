//! docs/specs/unit-split-mover AC-2: a split's tail, the unit's records a
//! pin kept in this node's log, read into the half each one routes to.

use std::time::Duration;

use oss_blob::{BlobStore, S3Op};
use oss_cluster::routing::{ShardMode, UnitLayout, routing_hash};
use oss_format::WalRecord;
use oss_writer::log::NodeLogTakeover;
use oss_writer::split::{Half, read_tail};

use crate::common::committer::{rec, rig, shard, window};

fn gets(store: &dyn BlobStore) -> u64 {
    [S3Op::Get, S3Op::GetRange, S3Op::Head]
        .into_iter()
        .map(|op| store.meter().count(op))
        .sum()
}

#[test]
fn the_tail_routes_each_record_above_the_commit_to_its_half_once_and_skips_other_shards() {
    let r = rig(window(0));
    let split = UnitLayout::initial(ShardMode::Adaptive, 1)
        .expect("layout")
        .plan_split(0)
        .expect("plan");
    let _pin = r
        .committer
        .pin(&shard(1), Duration::from_secs(600), 100)
        .expect("pinned");
    // Seq 1 is in the commit the halves were built from; 2 to 9 are not.
    for seq in 1..=4 {
        r.committer
            .commit(&shard(1), 1, &[rec(&format!("d{seq}"), seq)])
            .expect("lands");
        r.committer
            .commit(&shard(2), 1, &[rec("other", seq)])
            .expect("lands");
    }
    let routed = WalRecord::index("r".to_owned(), "{}".to_owned(), 5, 1, 1)
        .with_routing(Some("k"))
        .expect("routed");
    let last = r
        .committer
        .commit(&shard(1), 1, &[routed, rec("d6", 6)])
        .expect("lands")
        .expect("some");
    r.committer.on_published(&shard(1), last);
    let held = r.committer.held_runs(&shard(1)).expect("held");
    let own = NodeLogTakeover::new(r.log.clone(), Vec::new(), "node-1", 1);

    let before = gets(r.store.as_ref());
    let mut seen = Vec::new();
    let end = read_tail(&own, &held, &shard(1), None, 1, &split, |half, record| {
        seen.push((half, record.id().to_owned()));
        Ok(())
    })
    .expect("reads");
    let blobs = gets(r.store.as_ref()) - before;
    assert_eq!(end, Some(last));
    let want: Vec<(Half, String)> = ["d2", "d3", "d4", "r", "d6"]
        .into_iter()
        .map(|id| {
            let value = if id == "r" { "k" } else { id };
            let half = if split.left.covers(routing_hash(value)) {
                Half::Left
            } else {
                Half::Right
            };
            (half, id.to_owned())
        })
        .collect();
    assert_eq!(
        seen, want,
        "in log order, by routing, the commit's seq left out"
    );
    assert!(
        seen.iter().any(|(h, _)| *h == Half::Left) && seen.iter().any(|(h, _)| *h == Half::Right)
    );
    assert_eq!(
        blobs, 9,
        "a header a blob, a slice a blob holding records above the commit"
    );

    // Phase two: only what landed after the first read's end.
    let more = r
        .committer
        .commit(&shard(1), 1, &[rec("d7", 7)])
        .expect("lands")
        .expect("some");
    let held = r.committer.held_runs(&shard(1)).expect("held");
    let mut later = Vec::new();
    let before = gets(r.store.as_ref());
    let end = read_tail(&own, &held, &shard(1), end, 1, &split, |_, record| {
        later.push(record.id().to_owned());
        Ok(())
    })
    .expect("reads");
    assert_eq!(later, ["d7"]);
    assert_eq!(end, Some(more));
    assert_eq!(
        gets(r.store.as_ref()) - before,
        2,
        "the new blob's header and slice"
    );
    let before = gets(r.store.as_ref());
    let nothing = read_tail(&own, &held, &shard(1), end, 1, &split, |_, _| Ok(())).expect("reads");
    assert_eq!(nothing, end, "nothing new: where it was");
    assert_eq!(gets(r.store.as_ref()), before, "and no read");
}

#[test]
fn a_failing_consumer_stops_the_read_with_its_reason() {
    let r = rig(window(0));
    let split = UnitLayout::initial(ShardMode::Adaptive, 1)
        .expect("layout")
        .plan_split(0)
        .expect("plan");
    r.committer
        .commit(&shard(1), 1, &[rec("a", 1), rec("b", 2)])
        .expect("lands");
    let held = r.committer.held_runs(&shard(1)).expect("held");
    let own = NodeLogTakeover::new(r.log.clone(), Vec::new(), "node-1", 1);
    let mut calls = 0;
    let failed = read_tail(&own, &held, &shard(1), None, 0, &split, |_, _| {
        calls += 1;
        Err("the half refused it".to_owned())
    })
    .expect_err("stops");
    assert_eq!(calls, 1);
    assert!(
        failed.to_string().contains("the half refused it"),
        "{failed}"
    );
}

#[test]
fn a_record_the_commit_holds_is_left_out_of_a_slice_that_also_holds_later_ones() {
    let r = rig(window(0));
    let split = UnitLayout::initial(ShardMode::Adaptive, 1)
        .expect("layout")
        .plan_split(0)
        .expect("plan");
    r.committer
        .commit(&shard(1), 1, &[rec("a", 1), rec("b", 2)])
        .expect("lands");
    let held = r.committer.held_runs(&shard(1)).expect("held");
    let own = NodeLogTakeover::new(r.log.clone(), Vec::new(), "node-1", 1);
    let mut seen = Vec::new();
    read_tail(&own, &held, &shard(1), None, 1, &split, |_, record| {
        seen.push(record.id().to_owned());
        Ok(())
    })
    .expect("reads");
    assert_eq!(seen, ["b"]);
}

#[test]
fn a_record_outside_the_split_unit_stops_the_read() {
    let r = rig(window(0));
    // The layout after a first split, its left half split again: a record
    // of the right half routes to neither of the second split's halves.
    let whole = UnitLayout::initial(ShardMode::Adaptive, 1).expect("layout");
    let first = whole.plan_split(0).expect("plan");
    let split = whole
        .apply(first)
        .expect("applied")
        .plan_split(first.left.id)
        .expect("plan");
    let outside = (0..)
        .map(|n| format!("x{n}"))
        .find(|id| first.right.covers(routing_hash(id)))
        .expect("an id of the right half");
    r.committer
        .commit(&shard(1), 1, &[rec(&outside, 1)])
        .expect("lands");
    let held = r.committer.held_runs(&shard(1)).expect("held");
    let own = NodeLogTakeover::new(r.log.clone(), Vec::new(), "node-1", 1);
    let failed =
        read_tail(&own, &held, &shard(1), None, 0, &split, |_, _| Ok(())).expect_err("outside");
    assert!(
        failed.to_string().contains("routes to neither half"),
        "{failed}"
    );
}
