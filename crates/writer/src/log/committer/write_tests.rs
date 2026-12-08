//! A window whose epoch state is gone is failed, not left unanswered, and
//! the next window opens a new epoch; each append outcome's effect on its
//! epoch.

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

#[test]
fn each_outcome_tracks_advances_and_ends_as_its_row_says() {
    use super::outcome::{Outcome, settle};
    use crate::log::epochs::EpochState;
    let shard = ShardKey::new("uuid-1", 1, None::<&str>);
    // (outcome, tracked at the slot, next after, epoch kept)
    for (outcome, tracked, next, kept) in [
        (Outcome::Landed, true, 4, true),
        (Outcome::NotLanded, false, 2, false),
        (Outcome::Unknown { end: true }, true, 2, false),
        (Outcome::Unknown { end: false }, true, 4, true),
    ] {
        let c = committer();
        let mut inner = c.lock();
        inner.epochs.insert(
            9,
            EpochState {
                next: 2,
                ..EpochState::default()
            },
        );
        inner.current = Some(9);
        settle(&mut inner, 9, 3, [shard.clone()], outcome);
        let state = inner.epochs.get(&9).expect("kept state");
        assert_eq!(
            state.unpublished.contains_key(&shard),
            tracked,
            "{outcome:?} tracking"
        );
        if tracked {
            let runs = state.unpublished.get(&shard).expect("tracked");
            assert_eq!(
                runs.first().map(|r| r.from),
                Some(3),
                "{outcome:?} at the slot"
            );
        }
        assert_eq!(state.next, next, "{outcome:?} next");
        assert_eq!(state.writing, kept, "{outcome:?} writing");
        assert_eq!(inner.current, kept.then_some(9), "{outcome:?} current");
    }
}

#[test]
fn a_pending_slot_holds_the_trim_while_later_windows_land() {
    use super::outcome::{Outcome, settle};
    use crate::log::epochs::EpochState;
    let shard = ShardKey::new("uuid-1", 1, None::<&str>);
    let other = ShardKey::new("uuid-2", 0, None::<&str>);
    let c = committer();
    let mut inner = c.lock();
    inner.epochs.insert(9, EpochState::default());
    inner.current = Some(9);
    settle(
        &mut inner,
        9,
        0,
        [shard.clone()],
        Outcome::Unknown { end: false },
    );
    settle(&mut inner, 9, 1, [other], Outcome::Landed);
    let state = inner.epochs.get(&9).expect("kept");
    assert_eq!((state.next, state.trim_point()), (2, 0));
    drop(inner);
    let positions = c.positions();
    assert_eq!(positions.len(), 1);
    assert_eq!((positions[0].epoch, positions[0].trim), (9, 0));
}

#[test]
fn an_epoch_whose_state_is_gone_is_left_alone() {
    use super::outcome::{Outcome, settle};
    let c = committer();
    let mut inner = c.lock();
    inner.current = Some(9);
    settle(
        &mut inner,
        9,
        0,
        [ShardKey::new("uuid-1", 1, None::<&str>)],
        Outcome::Unknown { end: true },
    );
    assert!(inner.epochs.is_empty());
    assert_eq!(inner.current, Some(9));
}
