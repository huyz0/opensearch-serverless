//! Closing an index on a member's real writers over an emulated bucket:
//! the close's two phases on a held primary, writes refused once its
//! block is applied, and a closed copy opening nothing.

use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_cluster_state::map::Set;
use oss_transport::actions::write::{BulkOperation, BulkRequest, UNASSIGNED_SEQ_NO};

use super::super::super::super::shard_actions::CloseAsk;
use super::super::super::closed::{Closing, INDEX_CLOSED_BLOCK_ID};
use super::super::super::engine::Engine;
use super::super::super::support::INDEX;
use super::{Member, copy, held, hybrid, member, write};

/// `state` with a close's block on `logs`, of `uuid`.
fn blocked(state: &ClusterState, uuid: &str) -> ClusterState {
    let mut state = state.clone();
    let block = ClusterBlock {
        id: INDEX_CLOSED_BLOCK_ID,
        uuid: Some(uuid.to_owned()),
        description: "index preparing to close".to_owned(),
        levels: vec![1],
        retryable: false,
        disable_state_persistence: false,
        status: "FORBIDDEN".to_owned(),
        allow_release_resources: false,
    };
    state
        .blocks
        .indices
        .insert(INDEX.to_owned(), Set::from_vec(vec![block]));
    state
}

/// `state` with `logs` closed.
fn closed(state: &ClusterState) -> ClusterState {
    let mut state = blocked(state, "closed");
    let mut index = state.metadata.indices.remove(INDEX).unwrap();
    index.state = 1;
    state.metadata.indices.insert(INDEX.to_owned(), index);
    state
}

/// A member's writers, shared, and the [`Closing`] engine over them
/// reading the applied state from `applied`; the rest of the member kept.
struct Closer {
    engine: Closing,
    writers: Arc<super::Writers>,
    applied: Arc<Mutex<Option<Arc<ClusterState>>>>,
    _rest: (
        Arc<std::sync::atomic::AtomicBool>,
        super::super::super::Bucket,
    ),
}

fn closer(member: Member) -> Closer {
    let Member {
        writers,
        holding,
        _bucket,
    } = member;
    let role = Arc::clone(&writers.role);
    let writers = Arc::new(writers);
    let applied: Arc<Mutex<Option<Arc<ClusterState>>>> = Arc::default();
    let read = Arc::clone(&applied);
    let engine = Closing::new(
        Arc::clone(&writers) as Arc<dyn Engine>,
        Arc::new(move || read.lock().unwrap().clone()),
        Arc::new(move |uuid: &str, shard: u32| role.verify_published(uuid, shard)),
    );
    Closer {
        engine,
        writers,
        applied,
        _rest: (holding, _bucket),
    }
}

impl Closer {
    fn apply(&self, state: &ClusterState) {
        *self.applied.lock().unwrap() = Some(Arc::new(state.clone()));
    }
}

fn ask(state: &ClusterState, uuid: &str, phase1: bool) -> CloseAsk {
    CloseAsk {
        shard: copy(state, true).shard,
        block_id: INDEX_CLOSED_BLOCK_ID,
        block_uuid: Some(uuid.to_owned()),
        phase1,
    }
}

fn bulk(engine: &Closing, id: &str) -> Result<(), String> {
    engine
        .bulk(BulkRequest {
            index: INDEX.into(),
            shard: 0,
            operations: vec![BulkOperation {
                id: id.into(),
                source: "{}".into(),
                if_seq_no: UNASSIGNED_SEQ_NO,
                ..BulkOperation::default()
            }],
            ..BulkRequest::default()
        })
        .map(|_| ())
        .map_err(|e| e.message.unwrap_or_default())
}

#[test]
fn a_held_primary_verifies_only_under_the_closes_block_and_publishes_every_write() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = closer(member(&store, "member-1"));
    one.engine.open(&state, &copy(&state, true)).unwrap();
    one.apply(&state);
    assert!(write(&one.writers, "a").failure.is_none());
    assert!(write(&one.writers, "b").failure.is_none());
    // No block applied here yet, or another close's: refused, both phases.
    for applied in [state.clone(), blocked(&state, "another close")] {
        one.apply(&applied);
        for phase1 in [true, false] {
            let refused = one
                .engine
                .verify_close(&ask(&state, "this close", phase1))
                .unwrap_err();
            assert!(
                refused
                    .message
                    .as_deref()
                    .unwrap_or_default()
                    .contains("must be blocked by [4]"),
                "{refused:?}"
            );
        }
    }
    one.apply(&blocked(&state, "this close"));
    let puts = store.meter().count(S3Op::Put);
    one.engine
        .verify_close(&ask(&state, "this close", true))
        .unwrap();
    assert_eq!(
        store.meter().count(S3Op::Put),
        puts,
        "the sync pass writes nothing"
    );
    one.engine
        .verify_close(&ask(&state, "this close", false))
        .unwrap();
    let published = store.meter().count(S3Op::Put);
    assert!(published > puts, "the verify pass publishes the two writes");
    // Asked again, nothing is left to publish.
    one.engine
        .verify_close(&ask(&state, "this close", false))
        .unwrap();
    assert_eq!(store.meter().count(S3Op::Put), published);
    assert!(
        held(&one.writers, &state),
        "verified, the primary stays held"
    );
}

#[test]
fn a_write_is_refused_once_the_closes_block_is_applied() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = closer(member(&store, "member-1"));
    one.engine.open(&state, &copy(&state, true)).unwrap();
    one.apply(&state);
    bulk(&one.engine, "a").unwrap();
    one.apply(&blocked(&state, "this close"));
    let refused = bulk(&one.engine, "b").unwrap_err();
    assert!(refused.contains("blocked by [4]"), "{refused}");
    one.apply(&state);
    bulk(&one.engine, "c").unwrap();
}

#[test]
fn a_primary_not_held_here_cannot_verify() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = closer(member(&store, "member-1"));
    one.apply(&blocked(&state, "this close"));
    let refused = one
        .engine
        .verify_close(&ask(&state, "this close", false))
        .unwrap_err();
    assert!(
        refused
            .message
            .as_deref()
            .unwrap_or_default()
            .contains("does not hold"),
        "{refused:?}"
    );
}

#[test]
fn a_copy_of_a_closed_index_opens_nothing_and_opens_again_once_the_index_does() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = closer(member(&store, "member-1"));
    one.engine.open(&state, &copy(&state, true)).unwrap();
    assert!(write(&one.writers, "a").failure.is_none());
    // The open copy closes (its head given back), then the closed index's
    // copies are routed again: neither the primary nor a replica opens.
    one.engine.close(&copy(&state, true).shard);
    let shut = closed(&state);
    for primary in [true, false] {
        assert_eq!(
            one.engine.prepare(&shut, &copy(&shut, primary)),
            super::super::super::engine::Prepared::Ready
        );
        one.engine.open(&shut, &copy(&shut, primary)).unwrap();
        assert!(!held(&one.writers, &state), "primary {primary}");
    }
    one.engine.promote(&shut, &copy(&shut, true)).unwrap();
    assert!(!held(&one.writers, &state));
    // Opened again, the primary takes its head and reads the write.
    one.engine.open(&state, &copy(&state, true)).unwrap();
    assert!(held(&one.writers, &state));
    assert!(super::found(&one.writers, "a"));
}
