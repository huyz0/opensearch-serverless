//! Closing an index on a member's real writers over an emulated bucket:
//! the close's two phases on a held primary, writes refused once its
//! block is applied, and a closed copy opening nothing.

use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_cluster_state::map::Set;
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkOperation, BulkRequest, BulkResponse, UNASSIGNED_SEQ_NO};
use oss_transport::exception::RemoteException;

use super::super::super::super::shard_actions::{CloseAsk, SearchAsk, Searched, refuse};
use super::super::super::closed::{Closing, INDEX_CLOSED_BLOCK_ID};
use super::super::super::engine::Engine;
use super::super::super::plan::Assigned;
use super::super::super::support::INDEX;
use super::{Member, copy, held, hybrid, member, write};

/// `state` with a close's block on `logs`, of `uuid`.
fn blocked(state: &ClusterState, uuid: &str) -> ClusterState {
    blocked_by(state, INDEX_CLOSED_BLOCK_ID, Some(uuid), &[1, 3])
}

/// `state` with block `id` on `logs`, of `uuid`.
fn blocked_by(state: &ClusterState, id: i32, uuid: Option<&str>, levels: &[i32]) -> ClusterState {
    let mut state = state.clone();
    let block = ClusterBlock {
        id,
        uuid: uuid.map(str::to_owned),
        description: "a test's block".to_owned(),
        levels: levels.to_vec(),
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
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    index.state = 1;
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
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
        closing: true,
        writes: true,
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
    // NodeClosedException: the coordinator retries after the next state
    // and refuses the write itself, with the Java's own exception.
    let kind = one
        .engine
        .bulk(BulkRequest {
            index: INDEX.into(),
            shard: 0,
            ..BulkRequest::default()
        })
        .unwrap_err()
        .kind;
    assert_eq!(
        kind,
        Some(oss_transport::exception::ExceptionKind::OpenSearch(9))
    );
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

/// An engine whose bulk waits until it is let go.
struct Held {
    go: Mutex<bool>,
    let_go: std::sync::Condvar,
    entered: std::sync::mpsc::SyncSender<()>,
}

impl Engine for Held {
    fn open(&self, _: &ClusterState, _: &Assigned) -> Result<(), String> {
        Ok(())
    }

    fn promote(&self, _: &ClusterState, _: &Assigned) -> Result<(), String> {
        Ok(())
    }

    fn drop_deleted(&self, _: &ShardId) {}

    fn forget_deleted(&self, _: &ClusterState) {}

    fn close(&self, _: &ShardId) {}

    fn bulk(&self, _: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        let _ = self.entered.try_send(());
        let mut go = self.go.lock().unwrap();
        while !*go {
            go = self.let_go.wait(go).unwrap();
        }
        Ok(BulkResponse::default())
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        Err(refuse::not_held_named(
            &request.index,
            request.index_uuid.as_deref(),
            request.shard,
        ))
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        Err(refuse::not_held(ask.shard))
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        Err(refuse::not_held(shard))
    }

    fn stats(&self, shard: &ShardId, _: &CommonStatsFlags) -> Result<CommonStats, RemoteException> {
        Err(refuse::not_held(shard))
    }
}

#[test]
fn the_verify_pass_publishes_only_once_the_writes_in_flight_are_answered() {
    let state = hybrid();
    let (entered, has_entered) = std::sync::mpsc::sync_channel(1);
    let inner = Arc::new(Held {
        go: Mutex::new(false),
        let_go: std::sync::Condvar::new(),
        entered,
    });
    let applied: Arc<Mutex<Option<Arc<ClusterState>>>> =
        Arc::new(Mutex::new(Some(Arc::new(state.clone()))));
    let read = Arc::clone(&applied);
    let published: Arc<Mutex<Vec<bool>>> = Arc::default();
    let seen = Arc::clone(&published);
    let gate = Arc::clone(&inner);
    let engine = Arc::new(Closing::new(
        Arc::clone(&inner) as Arc<dyn Engine>,
        Arc::new(move || read.lock().unwrap().clone()),
        // Records, at each publish, whether the write in flight was let go.
        Arc::new(move |_: &str, _: u32| {
            seen.lock().unwrap().push(*gate.go.lock().unwrap());
            Ok(())
        }),
    ));
    // A write passes the block check before the block is applied, and is
    // still in the writer when the block arrives.
    let writing = {
        let engine = Arc::clone(&engine);
        std::thread::spawn(move || bulk(&engine, "a"))
    };
    has_entered.recv().unwrap();
    *applied.lock().unwrap() = Some(Arc::new(blocked(&state, "this close")));
    // A write arriving now is refused at once.
    assert!(bulk(&engine, "b").unwrap_err().contains("blocked by [4]"));
    let verifying = {
        let engine = Arc::clone(&engine);
        let ask = ask(&state, "this close", false);
        std::thread::spawn(move || engine.verify_close(&ask))
    };
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(
        published.lock().unwrap().is_empty(),
        "nothing published while a write is in flight"
    );
    *inner.go.lock().unwrap() = true;
    inner.let_go.notify_all();
    writing.join().unwrap().unwrap();
    verifying.join().unwrap().unwrap();
    assert_eq!(
        *published.lock().unwrap(),
        vec![true],
        "published once, after the write"
    );
}

#[test]
fn a_copy_held_open_is_closed_and_opened_again_when_its_index_closes_and_opens() {
    use super::super::super::plan::{Ledger, Step};
    use oss_stock_cluster_state::routing::shard::state as routing;
    let open = |version| {
        let mut s = super::super::super::support::test_state(
            version,
            "member-1",
            &[(0, true, routing::INITIALIZING, "a0")],
        );
        let index = hybrid().metadata.indices.get(INDEX).unwrap().clone();
        s.metadata.indices.insert(INDEX.to_owned(), index);
        s
    };
    let shut = |version| {
        let mut s = open(version);
        let mut index = std::sync::Arc::unwrap_or_clone(s.metadata.indices.remove(INDEX).unwrap());
        index.state = 1;
        s.metadata.indices.insert_shared(INDEX.to_owned(), index);
        s
    };
    let mut ledger = Ledger::default();
    let mut apply = |state: &ClusterState| {
        let steps = ledger.plan(state, "member-1");
        let mut seen = Vec::new();
        for step in steps {
            match step {
                Step::Close(shard) => {
                    ledger.closed(&shard);
                    seen.push("close".to_owned());
                }
                Step::Open(a) => {
                    seen.push(format!("open closed={} {}", a.closed, a.copy.allocation_id));
                    ledger.opened(a);
                }
                Step::Started(_) => {}
                other => seen.push(format!("{other:?}")),
            }
        }
        seen
    };
    assert_eq!(apply(&open(30)), ["open closed=false a0"]);
    assert!(apply(&open(31)).is_empty(), "nothing changed, nothing done");
    // Closed under the same allocation id: closed, then opened closed.
    assert_eq!(apply(&shut(32)), ["close", "open closed=true a0"]);
    assert!(apply(&shut(33)).is_empty());
    // Opened again, still the same allocation id.
    assert_eq!(apply(&open(34)), ["close", "open closed=false a0"]);
}

#[test]
fn an_index_block_is_verified_under_its_own_uuid_and_publishes_every_write() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = closer(member(&store, "member-1"));
    one.engine.open(&state, &copy(&state, true)).unwrap();
    one.apply(&state);
    assert!(write(&one.writers, "a").failure.is_none());
    let ask = CloseAsk {
        block_id: 8,
        phase1: false,
        closing: false,
        writes: true,
        ..ask(&state, "this block", false)
    };
    // The block not applied, or another of its uuid: refused, by name.
    for applied in [
        state.clone(),
        blocked_by(&state, 8, Some("another"), &[1, 3]),
    ] {
        one.apply(&applied);
        let refused = one.engine.verify_close(&ask).unwrap_err();
        assert!(
            refused
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("must be blocked by [8] before verifying the block"),
            "{refused:?}"
        );
    }
    one.apply(&blocked_by(&state, 8, Some("this block"), &[1, 3]));
    let puts = store.meter().count(S3Op::Put);
    one.engine.verify_close(&ask).unwrap();
    assert!(
        store.meter().count(S3Op::Put) > puts,
        "the verify publishes the acknowledged write"
    );
    assert!(
        held(&one.writers, &state),
        "verified, the primary stays held"
    );
}

#[test]
fn a_write_is_refused_under_the_write_and_read_only_blocks_however_set() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = closer(member(&store, "member-1"));
    one.engine.open(&state, &copy(&state, true)).unwrap();
    one.apply(&state);
    bulk(&one.engine, "a").unwrap();
    // The API block's uuid while it verifies, none once set, or set by
    // the index setting; read_only and read_only_allow_delete too.
    for (id, uuid) in [(8, Some("verifying")), (8, None), (5, None), (12, None)] {
        one.apply(&blocked_by(&state, id, uuid, &[1, 3]));
        let refused = bulk(&one.engine, "b").unwrap_err();
        assert!(refused.contains(&format!("blocked by [{id}]")), "{refused}");
    }
    // A cluster-wide read-only block refuses too.
    let mut global = state.clone();
    global.blocks.global = Set::from_vec(vec![ClusterBlock {
        id: 6,
        uuid: None,
        description: "cluster read-only (api)".to_owned(),
        levels: vec![1, 3],
        retryable: false,
        disable_state_persistence: false,
        status: "FORBIDDEN".to_owned(),
        allow_release_resources: false,
    }]);
    one.apply(&global);
    let refused = bulk(&one.engine, "b").unwrap_err();
    assert!(refused.contains("blocked by [6]"), "{refused}");
    // A read block (7) leaves writes alone.
    one.apply(&blocked_by(&state, 7, None, &[0]));
    bulk(&one.engine, "c").unwrap();
}
