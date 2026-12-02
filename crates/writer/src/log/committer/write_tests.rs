//! A window whose epoch state is gone is failed, not left unanswered, and
//! the next window opens a new epoch.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_format::{NodeLogEpoch, ShardKey, WalRecord};

use super::{CommitError, CommitterConfig, NodeLogCommitter};
use crate::log::{EpochLease, NodeLogStore, Refusal, ShardAdmission};

struct Lease;

impl EpochLease for Lease {
    fn record(&self, _: &[NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}

struct Admit;

impl ShardAdmission for Admit {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), Refusal> {
        Ok(())
    }
}

fn committer() -> NodeLogCommitter {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    // ALLOC: test rig, built once.
    let log = NodeLogStore::new(store as Arc<dyn BlobStore>, "", "node-1").expect("names");
    NodeLogCommitter::new(
        log,
        7,
        // ALLOC: test rig, built once.
        Box::new(Lease),
        Box::new(Admit),
        CommitterConfig {
            window: std::time::Duration::ZERO,
            ..CommitterConfig::default()
        },
    )
}

fn commit(c: &NodeLogCommitter, id: &str, seq: i64) -> Result<(), CommitError> {
    let shard = ShardKey::new("uuid-1", 1, None::<&str>);
    c.commit(
        &shard,
        1,
        // ALLOC: one test record.
        &[WalRecord::index(
            id.to_owned(),
            format!("{{\"n\":{seq}}}"),
            seq,
            1,
            1,
        )],
    )
    .map(|_| ())
}

#[test]
fn a_window_whose_epoch_state_is_gone_fails_and_the_next_opens_a_new_epoch() {
    let c = committer();
    commit(&c, "a", 1).expect("lands");
    assert_eq!(c.lock().current, Some(7));
    // The state is lost behind the committer's back.
    c.lock().epochs.clear();
    let lost = commit(&c, "b", 2).expect_err("not logged, so not acknowledged");
    assert!(matches!(lost, CommitError::Lost), "{lost:?}");
    assert_eq!(c.lock().current, None, "the epoch is closed");
    commit(&c, "c", 3).expect("the next window opens a new epoch and lands");
    assert_eq!(c.lock().current, Some(8));
}
