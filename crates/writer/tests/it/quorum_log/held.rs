//! docs/specs/ebs-accept EA-vi design L: the bytes a quorum committer's
//! epochs hold for shards that have not published are counted by the
//! upkeep, and the epoch being written rolls once it holds the log's
//! `roll_held_bytes`, so a stuck shard's epoch stops growing.

use oss_writer::log::Position;
use oss_writer::log::quorum::QuorumConfig;

use super::committer::crig;
use super::rig::config;
use crate::common::committer::{rec, shard, window};

fn at(epoch: u64, ordinal: u64) -> Position {
    Position { epoch, ordinal }
}

fn rolling(bytes: u64) -> QuorumConfig {
    QuorumConfig {
        roll_held_bytes: bytes,
        ..config()
    }
}

#[test]
fn an_epoch_held_past_the_bound_rolls_after_its_next_append() {
    let r = crig(rolling(1), window(0));
    let stuck = r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    assert_eq!(stuck, Some(at(1, 0)));
    assert_eq!(r.committer.held_bytes(), 0, "counted only by the upkeep");
    r.committer.quorum_upkeep();
    let held = r.committer.held_bytes();
    assert!(held > 0, "the stuck shard's entry");
    let last = r.committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    assert_eq!(last, Some(at(1, 1)), "lands, then the epoch rolls");
    let next = r.committer.commit(&shard(2), 1, &[rec("c", 1)]).unwrap();
    assert_eq!(next.map(|p| p.epoch), Some(2), "a new epoch");
    let stats = r.committer.quorum_stats().unwrap();
    assert_eq!(stats.rolled_held, 1);
    r.committer.on_published(&shard(2), next.unwrap());
    r.committer.on_published(&shard(2), at(1, 1));
    r.committer.quorum_upkeep();
    assert_eq!(
        r.committer.held_bytes(),
        // "a" and "b" encode to the same size.
        held * 2,
        "the stuck epoch's two entries, the new one none"
    );
    r.committer.on_published(&shard(1), at(1, 0));
    r.committer.quorum_upkeep();
    assert_eq!(r.committer.held_bytes(), 0, "everything published");
}

#[test]
fn with_no_bound_or_under_it_the_epoch_is_kept() {
    for bound in [0, 1 << 30] {
        let r = crig(rolling(bound), window(0));
        r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
        r.committer.quorum_upkeep();
        r.committer.commit(&shard(1), 1, &[rec("b", 1)]).unwrap();
        let next = r.committer.commit(&shard(1), 1, &[rec("c", 1)]).unwrap();
        assert_eq!(next, Some(at(1, 2)), "bound {bound}");
        assert_eq!(r.committer.quorum_stats().unwrap().rolled_held, 0);
    }
}
