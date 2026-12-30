//! A stock primary held here recovering a replica held on another Rust
//! member: files and operations sent while the primary keeps taking
//! writes, the copy tracked and then in sync, and a start the primary's
//! state does not list yet delayed until it does.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::map::Set;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_wire::bulk::BulkShardResponse;
use oss_stock_wire::bulk::actions::BULK_SHARD;
use oss_stock_wire::recovery::actions::START_RECOVERY;
use oss_stock_wire::recovery::{RecoveryResponse, StartRecoveryRequest};
use oss_testkit::TempDir;
use oss_transport::actions::read::GetRequest;
use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::node::DiscoveryNode;
use oss_transport::server::Handlers;
use oss_transport::stream::Input;

use super::super::committed::Committed;
use super::super::data_plane::{Assigned, Engine, INDEX, Prepared, routing, test_state};
use super::super::shard_actions::{Copy, Member, NoShards, Shards};
use super::peers::PeerCall;
use super::recovery::{Recoveries, StartCall};
use super::recovery_support::{Open, assigned, call, encode, settle, shard};
use super::replica_support::{Lead, shard_bulk_body};
use super::shards::lock;
use super::{StockShards, add_with_shard_actions};

pub(super) const PRIMARY_NODE: &str = "rust-1";
pub(super) const REPLICA_NODE: &str = "rust-2";

/// Handlers set once both members exist.
#[derive(Default)]
pub(super) struct Later(Mutex<Option<Handlers>>);

impl Later {
    fn call(&self, action: &str, body: &[u8]) -> Result<Vec<u8>, RemoteException> {
        let handlers = self.0.lock().unwrap().clone().unwrap();
        call(&handlers, action, body)
    }
}

/// Something done once, as the primary sends a step.
pub(super) type Hook = Box<dyn FnOnce() + Send>;

/// The replica's start requests, to the primary member's handlers, with
/// what each answered.
#[derive(Default)]
pub(super) struct ToPrimary {
    pub(super) primary: Later,
    pub(super) answers: Mutex<Vec<Result<RecoveryResponse, RemoteException>>>,
}

impl StartCall for ToPrimary {
    fn start(
        &self,
        _: &DiscoveryNode,
        request: &StartRecoveryRequest,
        _: &dyn Fn() -> bool,
    ) -> Result<(), CallError> {
        let answer = self
            .primary
            .call(START_RECOVERY, &encode(|o| request.write(o)))
            .map(|a| RecoveryResponse::read(&mut Input::new(&a)).unwrap());
        self.answers.lock().unwrap().push(answer.clone());
        answer.map(|_| ()).map_err(CallError::Remote)
    }
}

/// The primary's calls, to the replica member's handlers: before the
/// step named in `before`, its hook runs, and the step named in `fails`
/// fails once.
#[derive(Default)]
pub(super) struct ToReplica {
    pub(super) replica: Later,
    pub(super) before: Mutex<Option<(&'static str, Hook)>>,
    pub(super) fails: Mutex<Option<&'static str>>,
}

impl PeerCall for ToReplica {
    fn call(
        &self,
        _: &DiscoveryNode,
        action: &'static str,
        body: &[u8],
        _: Instant,
    ) -> Result<Vec<u8>, CallError> {
        let hook = {
            let mut before = self.before.lock().unwrap();
            match before.take() {
                Some((at, hook)) if at == action => Some(hook),
                other => {
                    *before = other;
                    None
                }
            }
        };
        if let Some(hook) = hook {
            hook();
        }
        if self
            .fails
            .lock()
            .unwrap()
            .take_if(|a| *a == action)
            .is_some()
        {
            return Err(CallError::Remote(RemoteException {
                kind: Some(ExceptionKind::Jdk(14)),
                message: Some(format!("{action} broke")),
                complete: true,
                ..RemoteException::default()
            }));
        }
        if action == oss_stock_wire::cluster_shard::actions::FAILURE {
            // The manager takes a shard failure.
            return Ok(Vec::new());
        }
        self.replica.call(action, body).map_err(CallError::Remote)
    }
}

/// The primary `a0` started on the first node; with `replica`, `r1`
/// initializing on the second.
pub(super) fn cluster(version: i64, replica: bool) -> ClusterState {
    let mut state = test_state(version, PRIMARY_NODE, &[(0, true, state::STARTED, "a0")]);
    let manager = state.nodes.cluster_manager.clone().unwrap();
    let mut node = state.nodes.nodes.get(&manager).unwrap().clone();
    node.id = REPLICA_NODE.to_owned();
    node.name = REPLICA_NODE.to_owned();
    node.ephemeral_id = format!("{REPLICA_NODE}-ephemeral");
    state.nodes.nodes.insert(REPLICA_NODE.to_owned(), node);
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.routing_table.indices.get(INDEX).unwrap().clone());
    let mut table = index.shards.get(&0).unwrap().clone();
    if replica {
        table
            .shards
            .push(routing(REPLICA_NODE, false, state::INITIALIZING, "r1"));
    }
    index.shards.insert(0, table);
    state
        .routing_table
        .indices
        .insert_shared(INDEX.to_owned(), index);
    let mut metadata =
        std::sync::Arc::unwrap_or_clone(state.metadata.indices.get(INDEX).unwrap().clone());
    let in_sync = Set::from_vec(vec!["a0".to_owned()]);
    metadata.in_sync_allocation_ids.insert(0, in_sync);
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), metadata);
    state
}

pub(super) struct Pair {
    pub(super) to_replica: Arc<ToReplica>,
    pub(super) primary: Arc<StockShards>,
    pub(super) primary_state: Arc<Committed>,
    pub(super) primary_handlers: Handlers,
    pub(super) replica: Arc<StockShards>,
    pub(super) starts: Arc<ToPrimary>,
}

/// A member `name` over `state`, its shard actions over `shards` of it.
fn member(
    root: &TempDir,
    (name, state): (&str, &ClusterState),
    calls: (Arc<dyn StartCall>, Arc<dyn PeerCall>),
    lead: bool,
) -> (Arc<StockShards>, Arc<Committed>, Handlers) {
    let committed = Arc::new(Committed::default());
    committed.applied(Arc::new(state.clone()));
    let recoveries = Arc::new(Recoveries::new(Arc::clone(&committed), name.into(), calls));
    let stock = Arc::new(StockShards::new(
        root.path().join(name),
        name.into(),
        Arc::new(Open),
        recoveries,
    ));
    let shards: Arc<dyn Shards> = if lead {
        Arc::new(Lead(Arc::clone(&stock)))
    } else {
        Arc::new(NoShards)
    };
    let mut handlers = Handlers::new();
    add_with_shard_actions(&mut handlers, shards, Member::default(), Some(&stock));
    (stock, committed, handlers)
}

/// Both members, the primary opened over `primary_state`, the replica's
/// state listing its copy.
pub(super) fn pair(root: &TempDir, primary_state: &ClusterState) -> Pair {
    pair_over(root, primary_state, &cluster(2, true))
}

/// [`pair`], the replica member over `replica_state`.
pub(super) fn pair_over(
    root: &TempDir,
    primary_state: &ClusterState,
    replica_state: &ClusterState,
) -> Pair {
    let to_replica = Arc::new(ToReplica::default());
    let starts = Arc::new(ToPrimary::default());
    let (primary, primary_committed, primary_handlers) = member(
        root,
        (PRIMARY_NODE, primary_state),
        (
            Arc::new(super::tests::NoStart),
            Arc::clone(&to_replica) as Arc<dyn PeerCall>,
        ),
        true,
    );
    let (replica, _, replica_handlers) = member(
        root,
        (REPLICA_NODE, replica_state),
        (
            Arc::clone(&starts) as Arc<dyn StartCall>,
            Arc::new(super::peers::NoPeers),
        ),
        false,
    );
    *to_replica.replica.0.lock().unwrap() = Some(replica_handlers.clone());
    *starts.primary.0.lock().unwrap() = Some(primary_handlers.clone());
    let copy = Assigned {
        copy: Copy {
            allocation_id: "a0".into(),
            primary: true,
            primary_term: 1,
        },
        initializing: false,
        recovery: "new shard recovery",
        ..assigned("a0")
    };
    primary.open(primary_state, &copy).unwrap();
    Pair {
        to_replica,
        primary,
        primary_state: primary_committed,
        primary_handlers,
        replica,
        starts,
    }
}

pub(super) fn write(pair: &Pair, ids: &[&str]) -> BulkShardResponse {
    let answer = call(&pair.primary_handlers, BULK_SHARD, &shard_bulk_body(ids)).unwrap();
    BulkShardResponse::read(&mut Input::new(&answer)).unwrap()
}

fn seq_no(stock: &StockShards, id: &str) -> Option<i64> {
    let got = stock
        .get(&GetRequest {
            index: INDEX.into(),
            shard: 0,
            id: id.into(),
            realtime: true,
            ..GetRequest::default()
        })
        .unwrap();
    got.found.then_some(got.seq_no)
}

/// Recovers `r1` on the replica member as its data plane does, then opens it.
fn recover(pair: &Pair) {
    let state = cluster(2, true);
    let copy = assigned("r1");
    assert!(matches!(
        settle(&pair.replica, &state, &copy),
        Prepared::Ready
    ));
    pair.replica.open(&state, &copy).unwrap();
}

fn in_sync(pair: &Pair) -> Option<bool> {
    let slot = pair.primary.slot(&shard()).unwrap();
    let mut held = lock(&slot);
    held.with_primary(|_, group| group.in_sync("r1")).flatten()
}

// AC-1, AC-2, AC-3
#[test]
fn a_rust_primary_recovers_a_replica_and_then_sends_it_every_write() {
    let root = TempDir::new("stock-primary-source");
    let pair = pair(&root, &cluster(2, true));
    write(&pair, &["a", "b", "c"]);
    {
        let slot = pair.primary.slot(&shard()).unwrap();
        lock(&slot).with(|s| s.flush(true).unwrap()).unwrap();
    }
    // In the translog only, past the commit.
    write(&pair, &["d", "e"]);

    recover(&pair);
    let answers = pair.starts.answers.lock().unwrap();
    let answer = answers.last().unwrap().as_ref().unwrap();
    assert!(
        !answer.phase1_file_names.is_empty(),
        "file based: {answer:?}"
    );
    assert_eq!(
        answer.phase2_operations, 2,
        "the operations past the commit"
    );
    drop(answers);
    for (id, seq) in [("a", 0), ("c", 2), ("e", 4)] {
        assert_eq!(seq_no(&pair.replica, id), Some(seq), "{id}");
    }
    assert_eq!(in_sync(&pair), Some(true));

    // The copy is tracked: the next write reaches it.
    let next = write(&pair, &["f"]);
    assert_eq!((next.shard_info.total, next.shard_info.successful), (2, 2));
    assert_eq!(seq_no(&pair.replica, "f"), Some(5));
}

// AC-4
#[test]
fn a_start_the_primarys_state_does_not_list_is_delayed_until_it_does() {
    let root = TempDir::new("stock-primary-source-delay");
    let pair = pair(&root, &cluster(1, false));
    write(&pair, &["a"]);
    let started = std::thread::scope(|scope| {
        let recovering = scope.spawn(|| recover(&pair));
        // The replica asks before the primary applied the state placing it.
        let by = Instant::now() + std::time::Duration::from_secs(10);
        while pair.starts.answers.lock().unwrap().is_empty() && Instant::now() < by {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        pair.primary_state.applied(Arc::new(cluster(2, true)));
        recovering.join()
    });
    assert!(started.is_ok());
    let answers = pair.starts.answers.lock().unwrap();
    let delayed = answers[0].as_ref().unwrap_err();
    assert_eq!(delayed.root().kind, Some(ExceptionKind::OpenSearch(92)));
    assert!(answers.last().unwrap().is_ok());
    drop(answers);
    assert_eq!(seq_no(&pair.replica, "a"), Some(0));
}

// AC-4
#[test]
fn a_start_for_a_shard_not_held_here_is_a_shard_not_found() {
    let root = TempDir::new("stock-primary-source-none");
    let pair = pair(&root, &cluster(2, true));
    let start = StartRecoveryRequest {
        recovery_id: 7,
        target_allocation_id: "r1".into(),
        shard: oss_stock_wire::shard::ShardId { id: 3, ..shard() },
        ..sample_start(&pair)
    };
    let refused = call(
        &pair.primary_handlers,
        START_RECOVERY,
        &encode(|o| start.write(o)),
    )
    .unwrap_err();
    assert_eq!(refused.root().kind, Some(ExceptionKind::OpenSearch(11)));

    // A copy of an index marked for a storage mode opens from the bucket:
    // refused, never retried.
    let mut marked = cluster(3, true);
    let mut metadata =
        std::sync::Arc::unwrap_or_clone(marked.metadata.indices.get(INDEX).unwrap().clone());
    metadata.settings.0.insert(
        "index.routing.allocation.require.oss_storage_hybrid".into(),
        oss_stock_cluster_state::SettingValue::String("true".into()),
    );
    marked
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), metadata);
    pair.primary_state.applied(Arc::new(marked));
    let refused = call(
        &pair.primary_handlers,
        START_RECOVERY,
        &encode(|o| start.write(o)),
    )
    .unwrap_err();
    assert_eq!(refused.root().kind, Some(ExceptionKind::Jdk(14)));
}

/// A start request as the replica member sends it.
pub(super) fn sample_start(pair: &Pair) -> StartRecoveryRequest {
    let state = cluster(2, true);
    let node = |id: &str| state.nodes.nodes.get(id).unwrap().clone();
    let _ = pair;
    StartRecoveryRequest {
        parent: oss_transport::stream::TaskId::EMPTY,
        recovery_id: 1,
        shard: shard(),
        target_allocation_id: "r1".into(),
        source_node: node(PRIMARY_NODE),
        target_node: node(REPLICA_NODE),
        metadata: oss_stock_wire::gateway::store::MetadataSnapshot::default(),
        primary_relocation: false,
        starting_seq_no: -2,
    }
}

// AC-5
#[test]
fn writes_during_a_recovery_reach_the_copy() {
    let root = TempDir::new("stock-primary-source-writes");
    let pair = Arc::new(pair(&root, &cluster(2, true)));
    write(&pair, &["a", "b"]);
    let during = Arc::clone(&pair);
    *pair.to_replica.before.lock().unwrap() = Some((
        oss_stock_wire::recovery::actions::TRANSLOG_OPS,
        Box::new(move || {
            // Tracked by now: sent to the copy as a replica phase.
            let answer = write(&during, &["w"]);
            assert_eq!(answer.shard_info.successful, 2, "{answer:?}");
        }),
    ));
    recover(&pair);
    assert_eq!(seq_no(&pair.replica, "w"), Some(2));
    assert_eq!(seq_no(&pair.replica, "b"), Some(1));
    assert_eq!(in_sync(&pair), Some(true));
}

// The copy keeps and persists the leases the operations carried.
#[test]
fn a_recovered_copy_holds_its_primarys_leases() {
    let root = TempDir::new("stock-primary-source-leases");
    let pair = pair(&root, &cluster(2, true));
    write(&pair, &["a"]);
    let slot = pair.primary.slot(&shard()).unwrap();
    let leases = lock(&slot)
        .with_primary(|_, group| {
            group
                .tracker_mut()
                .add_retention_lease("a-follower", 0, "ccr", 1)
                .unwrap()
                .1
        })
        .unwrap();
    recover(&pair);
    // The primary's, with the copy's own lease the recovery made.
    let now = lock(&slot).with_primary(|_, g| g.leases().clone()).unwrap();
    assert!(now.contains("a-follower") && now.version() > leases.version());
    let replica = pair.replica.slot(&shard()).unwrap();
    assert_eq!(lock(&replica).leases.current(), &now);
    let persisted = super::lease_state::read(&pair.replica.dir(&shard())).unwrap();
    assert_eq!(persisted.as_ref(), Some(&now));
}

// AC-6
#[test]
fn a_recovery_failing_part_way_gives_back_its_copy_and_may_run_again() {
    let root = TempDir::new("stock-primary-source-fails");
    let pair = pair(&root, &cluster(2, true));
    write(&pair, &["a"]);
    {
        let slot = pair.primary.slot(&shard()).unwrap();
        lock(&slot).with(|s| s.flush(true).unwrap()).unwrap();
    }
    *pair.to_replica.fails.lock().unwrap() = Some(oss_stock_wire::recovery::actions::FILE_CHUNK);
    let state = cluster(2, true);
    let copy = assigned("r1");
    assert!(matches!(
        settle(&pair.replica, &state, &copy),
        Prepared::Failed(_)
    ));
    // The primary goes on, and a new attempt is not taken for a duplicate.
    assert_eq!(write(&pair, &["b"]).shard_info.successful, 1);
    let slot = pair.primary.slot(&shard()).unwrap();
    let fresh = lock(&slot)
        .with_primary(|_, group| {
            let fresh = group.begin_source("r1");
            group.end_source("r1");
            fresh
        })
        .unwrap();
    assert!(fresh, "the failed recovery is no longer registered");
}

// AC-4
#[test]
fn a_second_start_while_one_runs_is_delayed() {
    let root = TempDir::new("stock-primary-source-twice");
    let pair = pair(&root, &cluster(2, true));
    let slot = pair.primary.slot(&shard()).unwrap();
    lock(&slot).with_primary(|_, group| assert!(group.begin_source("r1")));
    let start = sample_start(&pair);
    let twice = call(
        &pair.primary_handlers,
        START_RECOVERY,
        &encode(|o| start.write(o)),
    )
    .unwrap_err();
    assert_eq!(twice.root().kind, Some(ExceptionKind::OpenSearch(92)));
}
