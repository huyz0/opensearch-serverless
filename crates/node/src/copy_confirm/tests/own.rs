//! docs/specs/ebs-accept AC-6, the writer's side: the writer keeps its own
//! copy through its holder path, read from its own directory, and the shard
//! is in its holdings record before the keep returns; draining or not. An
//! ask naming source nodes never falls back to the object store.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use oss_blob::copy::RangeSource;
use oss_blob::{BlobError, BlobResult, ByteRange, ChunkSink, GetOutcome, StateStore};
use oss_cluster::holdings::Holdings;
use oss_cluster::pins::{CommitKey, Files};
use oss_transport::actions::copy_confirm::{CopyFile, Refusal};

use super::{FakeState, Gated, ask, recorded};
use crate::copy_confirm::{Activity, CopyFailure, CopyFiles, GroupRecord, Holder, HolderState};

/// A source that is never read: the copier is a fake.
struct Directory;

impl RangeSource for Directory {
    fn get_range(
        &self,
        _key: &str,
        _range: ByteRange,
        _buf: &mut [u8],
        _sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        Err(BlobError::NotFound)
    }
}

/// A copier that keeps own copies only, checking nothing is recorded yet.
struct OwnCopier {
    state: Arc<Gated>,
    kept: Mutex<Vec<(String, CommitKey, Files, usize)>>,
    fail: Mutex<Option<CopyFailure>>,
    /// The deadline each copy from named sources was given.
    peer_untils: Mutex<Vec<Option<std::time::Instant>>>,
    /// Copies from named sources succeed.
    peers_hold: std::sync::atomic::AtomicBool,
    /// The single sets let go of.
    dropped: Mutex<Vec<(String, CommitKey)>>,
}

impl CopyFiles for OwnCopier {
    fn copy(
        &self,
        _: (&str, Option<&str>),
        _: CommitKey,
        _: Files,
        _: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        panic!("the writer's own copy never reads the object store")
    }

    fn copy_from(
        &self,
        (shard, _): (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
        _source: &dyn RangeSource,
    ) -> Result<(), CopyFailure> {
        assert!(
            recorded(&self.state).is_empty(),
            "nothing recorded before the copy is done"
        );
        self.kept
            .lock()
            .unwrap()
            .push((shard.to_owned(), key, shape, files.len()));
        self.fail.lock().unwrap().map_or(Ok(()), Err)
    }

    fn copy_peers(
        &self,
        _: (&str, Option<&str>),
        _: (CommitKey, Files),
        _: &[CopyFile],
        (_, _, until): (&[String], bool, Option<std::time::Instant>),
    ) -> Result<(), CopyFailure> {
        self.peer_untils.lock().unwrap().push(until);
        if self.peers_hold.load(Ordering::Relaxed) {
            assert!(
                recorded(&self.state).is_empty(),
                "nothing recorded before the copy is done"
            );
            return Ok(());
        }
        Err(self.fail.lock().unwrap().unwrap_or(CopyFailure::NoSource))
    }

    fn release(&self, _: &str, _: u64) -> Result<(), CopyFailure> {
        Ok(())
    }

    fn drop_set(&self, shard: &str, key: CommitKey) -> Result<(), CopyFailure> {
        self.dropped.lock().unwrap().push((shard.to_owned(), key));
        Ok(())
    }
}

fn holder() -> (Holder, Arc<OwnCopier>, Arc<FakeState>, Arc<Gated>) {
    let state = Gated::new();
    let holdings = Holdings::claim(
        Arc::clone(&state) as Arc<dyn StateStore>,
        "b/",
        "node-1",
        "e1",
    )
    .unwrap();
    let copier = Arc::new(OwnCopier {
        state: Arc::clone(&state),
        kept: Mutex::default(),
        fail: Mutex::default(),
        peer_untils: Mutex::default(),
        peers_hold: std::sync::atomic::AtomicBool::new(false),
        dropped: Mutex::default(),
    });
    let node = Arc::new(FakeState::default());
    let holder = Holder::new(
        Arc::clone(&copier) as Arc<dyn CopyFiles>,
        Arc::new(GroupRecord::new(Arc::new(holdings))),
        Arc::clone(&node) as Arc<dyn HolderState>,
        Arc::new(Activity::default()),
    );
    (holder, copier, node, state)
}

/// [`holder`] over `activity`, its draining check asserting it is read
/// while the keep is in flight.
fn watched(activity: &Arc<Activity>) -> (Holder, Arc<FakeState>, Arc<Gated>) {
    let (_, copier, node, state) = holder();
    *node.watched.lock().unwrap() = Some(Arc::clone(activity));
    let holdings = Holdings::claim(
        Arc::clone(&state) as Arc<dyn StateStore>,
        "b/",
        "node-1",
        "e3",
    )
    .unwrap();
    let holder = Holder::new(
        copier as Arc<dyn CopyFiles>,
        Arc::new(GroupRecord::new(Arc::new(holdings))),
        Arc::clone(&node) as Arc<dyn HolderState>,
        Arc::clone(activity),
    );
    (holder, node, state)
}

// docs/specs/ebs-accept EA-v-d: a writer's own copy that may count is in
// flight from before the draining check and restarts the drain's quiet,
// as a holder's answer; once this node drains it is kept, recorded, and
// counts for nothing.
#[test]
fn an_own_copy_counts_and_is_waited_out_by_a_drain_only_while_not_draining() {
    use std::time::Duration;
    let activity = Arc::new(Activity::default());
    let (holder, _, state) = watched(&activity);
    assert_eq!(holder.keep_own_counted(&ask(3), &Directory), Ok(true));
    assert!(
        activity
            .quiet_for()
            .is_some_and(|q| q < Duration::from_secs(5)),
        "the counted copy restarts the quiet"
    );
    assert_eq!(recorded(&state), ["uuid/3"]);
    let fresh = Arc::new(Activity::default());
    let (holder, node, state) = watched(&fresh);
    node.draining.store(true, Ordering::Relaxed);
    assert_eq!(holder.keep_own_counted(&ask(4), &Directory), Ok(false));
    assert_eq!(fresh.quiet_for(), Some(Duration::MAX), "nothing confirmed");
    assert_eq!(recorded(&state), ["uuid/4"], "kept all the same");
}

#[test]
fn the_writers_own_copy_is_recorded_after_it_is_kept_draining_or_not() {
    let (holder, copier, node, state) = holder();
    node.draining.store(true, Ordering::Relaxed);
    assert_eq!(holder.keep_own(&ask(3), &Directory), Ok(()));
    let key = CommitKey {
        term: 1,
        generation: 1,
    };
    assert_eq!(
        *copier.kept.lock().unwrap(),
        [("uuid/3".to_owned(), key, Files::Whole, 3)]
    );
    assert_eq!(recorded(&state), ["uuid/3"]);
    node.invalid.store(true, Ordering::Relaxed);
    assert_eq!(holder.keep_own(&ask(4), &Directory), Err(Refusal::NotValid));
    assert_eq!(
        copier.kept.lock().unwrap().len(),
        1,
        "no copy when not valid"
    );
}

#[test]
fn a_failed_or_unrecorded_own_copy_is_not_kept() {
    let (holder, copier, _, state) = holder();
    *copier.fail.lock().unwrap() = Some(CopyFailure::NoRoom);
    assert_eq!(holder.keep_own(&ask(3), &Directory), Err(Refusal::NoRoom));
    assert!(recorded(&state).is_empty(), "nothing recorded");
    *copier.fail.lock().unwrap() = None;
    // Another process owns the record now: the copy cannot count.
    let _newer = Holdings::claim(
        Arc::clone(&state) as Arc<dyn StateStore>,
        "b/",
        "node-1",
        "e2",
    )
    .unwrap();
    assert_eq!(holder.keep_own(&ask(5), &Directory), Err(Refusal::NotOwned));
}

#[test]
fn an_ask_naming_sources_a_copier_cannot_reach_is_refused_unrecorded() {
    let (holder, copier, _, state) = holder();
    let mut flagged = ask(3);
    flagged.sources = vec!["w".to_owned()];
    // The fake copier panics on a bucket copy: the ask goes to copy_peers,
    // which reaches no source.
    assert_eq!(
        holder.confirm_after(&flagged, std::time::Duration::ZERO),
        oss_transport::actions::copy_confirm::CopyConfirmResponse::Refused(Refusal::NoPeerCopy)
    );
    assert!(copier.kept.lock().unwrap().is_empty());
    assert!(recorded(&state).is_empty(), "nothing recorded");
}

#[test]
fn a_copy_from_sources_is_given_the_askers_time_left_less_its_wait() {
    use std::time::{Duration, Instant};
    let (holder, copier, _, state) = holder();
    *copier.fail.lock().unwrap() = Some(CopyFailure::Expired);
    let mut flagged = ask(3);
    flagged.sources = vec!["w".to_owned()];
    flagged.deadline_millis = Some(5_000);
    let before = Instant::now();
    assert_eq!(
        holder.confirm_after(&flagged, Duration::from_millis(1_000)),
        oss_transport::actions::copy_confirm::CopyConfirmResponse::Refused(Refusal::Expired)
    );
    flagged.deadline_millis = None;
    let _ = holder.confirm_after(&flagged, Duration::ZERO);
    let untils = copier.peer_untils.lock().unwrap().clone();
    let until = untils[0].expect("a deadline");
    let left = until.duration_since(before);
    assert!(
        left <= Duration::from_millis(4_000) + Duration::from_millis(500)
            && left >= Duration::from_millis(3_900),
        "{left:?}"
    );
    assert_eq!(untils[1], None, "no deadline asked, none given");
    assert!(recorded(&state).is_empty());
}

// docs/specs/ebs-accept EA-iii-a: a successor's keep of the commit it opens
// from copies from the named nodes only, is recorded after the copy,
// draining or not, and is refused with nothing copied when no node is named.
#[test]
fn a_successors_keep_copies_from_named_nodes_and_is_recorded_after() {
    use std::time::{Duration, Instant};
    let (holder, copier, node, state) = holder();
    assert_eq!(
        holder.keep_taken(&ask(3), None),
        Err(Refusal::NoPeerCopy),
        "no source named"
    );
    assert!(
        copier.peer_untils.lock().unwrap().is_empty(),
        "nothing copied"
    );
    let mut taken = ask(3);
    taken.sources = vec!["w".to_owned(), "h".to_owned()];
    assert_eq!(holder.keep_taken(&taken, None), Err(Refusal::NoPeerCopy));
    assert!(recorded(&state).is_empty(), "nothing recorded");
    copier.peers_hold.store(true, Ordering::Relaxed);
    node.draining.store(true, Ordering::Relaxed);
    let until = Instant::now().checked_add(Duration::from_secs(30)).unwrap();
    assert_eq!(holder.keep_taken(&taken, Some(until)), Ok(()));
    assert_eq!(recorded(&state), ["uuid/3"]);
    assert_eq!(
        copier.peer_untils.lock().unwrap().last(),
        Some(&Some(until))
    );
    node.invalid.store(true, Ordering::Relaxed);
    assert_eq!(holder.keep_taken(&taken, None), Err(Refusal::NotValid));
}

// docs/specs/ebs-accept EA-vi design G: a keep of a shard on node disks
// naming no index is refused before anything is copied or recorded.
#[test]
fn a_keep_on_node_disks_naming_no_index_is_refused_unrecorded() {
    let (holder, copier, _node, state) = holder();
    copier.peers_hold.store(true, Ordering::Relaxed);
    let mut taken = ask(3);
    taken.sources = vec!["w".to_owned()];
    taken.index_name = None;
    assert_eq!(holder.keep_taken(&taken, None), Err(Refusal::CopyFailed));
    let mut own = ask(4);
    own.index_name = None;
    assert_eq!(holder.keep_own(&own, &Directory), Err(Refusal::CopyFailed));
    assert!(
        copier.peer_untils.lock().unwrap().is_empty(),
        "nothing copied"
    );
    assert!(copier.kept.lock().unwrap().is_empty(), "nothing copied");
    assert!(recorded(&state).is_empty(), "nothing recorded");
}

// docs/specs/metadata-on-state AC-44
#[test]
fn a_dropped_own_set_names_its_shard_and_key_and_a_bad_uuid_drops_nothing() {
    let (holder, copier, _node, state) = holder();
    let mut retaken = ask(3);
    retaken.term = 2;
    retaken.generation = 9;
    assert!(holder.drop_own(&retaken));
    let shard = format!("{}/3", retaken.index_uuid);
    assert_eq!(
        *copier.dropped.lock().unwrap(),
        [(
            shard,
            CommitKey {
                term: 2,
                generation: 9
            }
        )]
    );
    retaken.index_uuid = "a/b".to_owned();
    assert!(!holder.drop_own(&retaken));
    assert_eq!(copier.dropped.lock().unwrap().len(), 1);
    assert!(recorded(&state).is_empty(), "a drop records nothing");
}
