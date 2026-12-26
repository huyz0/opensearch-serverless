//! docs/specs/index-migration (AC-2, AC-3): a migration's tail, one
//! shard's records a pin kept in this node's log, handed over unrouted.

use std::time::Duration;

use oss_writer::log::NodeLogTakeover;
use oss_writer::split::read_shard_tail;

use crate::common::committer::{rec, rig, shard, window};

#[test]
fn the_shard_tail_hands_every_record_above_the_commit_in_log_order_with_deletes() {
    let r = rig(window(0));
    let _pin = r
        .committer
        .pin(&shard(1), Duration::from_secs(600), 100)
        .expect("pinned");
    for seq in 1..=3 {
        r.committer
            .commit(&shard(1), 1, &[rec(&format!("d{seq}"), seq)])
            .expect("lands");
        r.committer
            .commit(&shard(2), 1, &[rec("other", seq)])
            .expect("lands");
    }
    let gone = oss_format::WalRecord::deletion("d2".to_owned(), 4, 1, 2);
    let last = r
        .committer
        .commit(&shard(1), 1, &[gone])
        .expect("lands")
        .expect("some");
    let held = r.committer.held_runs(&shard(1)).expect("held");
    let own = NodeLogTakeover::new(r.log.clone(), Vec::new(), "node-1", 1);
    let mut seen = Vec::new();
    let end = read_shard_tail(&own, &held, &shard(1), None, 1, |record| {
        seen.push((record.id().to_owned(), record.is_deletion()));
        Ok(())
    })
    .expect("reads");
    assert_eq!(end, Some(last));
    assert_eq!(
        seen,
        [
            ("d2".to_owned(), false),
            ("d3".to_owned(), false),
            ("d2".to_owned(), true)
        ],
        "seq 1 is in the commit; other shards are left out"
    );
    let nothing = read_shard_tail(&own, &held, &shard(1), end, 1, |_| Ok(())).expect("reads");
    assert_eq!(nothing, end);
}
