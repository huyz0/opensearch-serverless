use std::sync::Arc;

use oss_doc::mapping::Mapping;
use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::{Index, ShardId};
use oss_stock_wire::stats::CommonStatsFlags;
use oss_testkit::TempDir;
use oss_transport::actions::read::GetRequest;
use oss_transport::actions::write::{BulkOperation, BulkRequest};
use oss_writer::index::{DEFERRED_MARK, GROWTH_MARK};

use super::super::committed::Committed;
use super::super::data_plane::{Assigned, Engine, NoBucket, test_state};
use super::super::placement::UUID;
use super::super::shard_actions::Copy;
use super::recovery::{Recoveries, StartCall};
use super::shards::{CLOSED_LATER, NOT_RECOVERED, RECOVERY_LATER};
use super::{Split, StockShards};
use crate::writer::GrowthGate;

use super::super::data_plane::INDEX;

/// The cluster's mapping as a gate: it names every new field, or none.
pub(super) struct Holds(pub(super) bool);

impl GrowthGate for Holds {
    fn held(&self, _: &str, _: &str, addition: &Mapping) -> Option<Arc<Mapping>> {
        self.0.then(|| Arc::new(addition.clone()))
    }
}

/// Recoveries no test of this file starts.
pub(super) fn idle_recoveries() -> Arc<Recoveries> {
    Arc::new(Recoveries::new(
        Arc::new(Committed::default()),
        "rust-1".into(),
        (Arc::new(NoStart), Arc::new(super::peers::NoPeers)),
    ))
}

/// A start request no primary answers.
pub(super) struct NoStart;

impl StartCall for NoStart {
    fn start(
        &self,
        _: &oss_transport::node::DiscoveryNode,
        _: &oss_stock_wire::recovery::StartRecoveryRequest,
        _: &dyn Fn() -> bool,
    ) -> Result<(), oss_transport::client::CallError> {
        Err(oss_transport::client::CallError::Refused)
    }
}

pub(super) fn shards(root: &TempDir) -> StockShards {
    StockShards::new(
        root.path().join("stock"),
        "rust-1".into(),
        Arc::new(Holds(true)),
        idle_recoveries(),
    )
}

pub(super) fn state() -> ClusterState {
    test_state(1, "rust-1", &[])
}

/// The recorded index's uuid.
fn uuid() -> String {
    state()
        .metadata
        .indices
        .get(INDEX)
        .unwrap()
        .settings
        .get(UUID)
        .unwrap()
        .to_owned()
}

pub(super) fn assigned(primary: bool, recovery: &'static str, allocation_id: &str) -> Assigned {
    Assigned {
        shard: ShardId {
            index: Index {
                name: INDEX.into(),
                uuid: uuid(),
            },
            id: 0,
        },
        copy: Copy {
            allocation_id: allocation_id.into(),
            primary,
            primary_term: 1,
        },
        initializing: true,
        relocation_target: false,
        recovery,
        closed: false,
    }
}

pub(super) fn index(id: &str, n: i32) -> BulkOperation<'static> {
    BulkOperation {
        id: id.into(),
        source: format!(r#"{{"n":{n}}}"#).into(),
        if_seq_no: -2,
        ..BulkOperation::default()
    }
}

type Answered = (i64, bool, Option<String>);

pub(super) fn bulk(engine: &dyn Engine, ops: Vec<BulkOperation<'static>>) -> Vec<Answered> {
    answered(engine, ops)
        .into_iter()
        .map(|(seq_no, created, _, failure)| (seq_no, created, failure))
        .collect()
}

/// Each outcome's sequence number, created, found and failure.
fn answered(
    engine: &dyn Engine,
    ops: Vec<BulkOperation<'static>>,
) -> Vec<(i64, bool, bool, Option<String>)> {
    engine
        .bulk(BulkRequest {
            index: INDEX.into(),
            shard: 0,
            operations: ops,
            ..BulkRequest::default()
        })
        .unwrap()
        .outcomes
        .into_iter()
        .map(|o| (o.seq_no, o.created, o.found, o.failure))
        .collect()
}

fn found(engine: &dyn Engine, id: &str) -> Option<String> {
    let answer = engine
        .get(&GetRequest {
            index: INDEX.into(),
            shard: 0,
            id: id.into(),
            realtime: true,
            ..GetRequest::default()
        })
        .unwrap();
    answer.found.then(|| answer.source.unwrap())
}

#[test]
fn a_new_primary_takes_writes_and_reads_them_back() {
    let root = TempDir::new("stock-shards-new");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    let outcomes = bulk(&engine, vec![index("1", 1), index("2", 2)]);
    assert_eq!(outcomes, vec![(0, true, None), (1, true, None)]);
    assert_eq!(found(&engine, "1").as_deref(), Some(r#"{"n":1}"#));
    // op_type=create of a live id is a conflict, and takes no number.
    let mut create = index("1", 9);
    create.require_absent = true;
    let refused = bulk(&engine, vec![create]);
    assert_eq!(refused[0].0, -2, "no sequence number");
    assert!(
        refused[0]
            .2
            .as_deref()
            .is_some_and(|f| f.contains("version conflict")),
        "{refused:?}"
    );
    let delete = BulkOperation {
        id: "2".into(),
        deletion: true,
        if_seq_no: -2,
        ..BulkOperation::default()
    };
    assert_eq!(
        answered(&engine, vec![delete.clone()])[0],
        (2, false, true, None)
    );
    // A delete of a missing id still takes a number, and is not found.
    assert_eq!(answered(&engine, vec![delete])[0], (3, false, false, None));
    // The only copy: the translog holds the global checkpoint the bulk reached.
    let held = engine.slot(&copy.shard).unwrap();
    let synced = held.lock().unwrap().with(|s| s.synced_global_checkpoint());
    assert_eq!(synced, Some(3));
    assert_eq!(found(&engine, "2"), None);
    engine.refresh(&copy.shard).unwrap();
    let stats = engine.stats(&copy.shard, &CommonStatsFlags::all()).unwrap();
    assert_eq!(stats.docs.map(|d| d.count), Some(1));
    // Every section asked is answered, at zero where not counted: Java's
    // `CommonStats.add` fails on some sections one copy leaves out.
    assert!(stats.request_cache.is_some() && stats.query_cache.is_some());
}

#[test]
fn a_closed_primary_reopens_from_its_own_files() {
    let root = TempDir::new("stock-shards-existing");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    bulk(&engine, vec![index("1", 1), index("2", 2)]);
    engine.close(&copy.shard);
    assert!(
        engine
            .get(&GetRequest {
                index: INDEX.into(),
                shard: 0,
                id: "1".into(),
                ..GetRequest::default()
            })
            .is_err(),
        "closed: not held"
    );
    let again = shards(&root);
    again
        .open(&state(), &assigned(true, "existing store recovery", "a0"))
        .unwrap();
    assert_eq!(found(&again, "2").as_deref(), Some(r#"{"n":2}"#));
    // The sequence numbers go on from the recovered checkpoint.
    assert_eq!(bulk(&again, vec![index("3", 3)])[0].0, 2);
}

#[test]
fn an_empty_store_recovery_starts_over_and_a_deleted_copy_leaves_no_files() {
    let root = TempDir::new("stock-shards-empty");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    bulk(&engine, vec![index("1", 1)]);
    engine.close(&copy.shard);
    engine
        .open(&state(), &assigned(true, "new shard recovery", "a1"))
        .unwrap();
    assert_eq!(found(&engine, "1"), None, "a new shard holds nothing");
    engine.drop_deleted(&copy.shard);
    assert!(!root.path().join("stock").join(uuid()).join("0").exists());
    assert!(engine.slot(&copy.shard).is_none());
}

#[test]
fn replicas_and_other_recoveries_are_failed_by_name() {
    let root = TempDir::new("stock-shards-later");
    let engine = shards(&root);
    assert_eq!(
        engine.open(&state(), &assigned(false, "peer recovery", "r0")),
        Err(NOT_RECOVERED.to_owned())
    );
    assert_eq!(
        engine.open(&state(), &assigned(true, "snapshot recovery", "a0")),
        Err(RECOVERY_LATER.to_owned())
    );
    let missing = assigned(true, "existing store recovery", "a0");
    assert!(
        engine
            .open(&state(), &missing)
            .unwrap_err()
            .contains("no shard files")
    );
    let mut closed = assigned(true, "new shard recovery", "a0");
    closed.closed = true;
    assert_eq!(engine.open(&state(), &closed), Err(CLOSED_LATER.to_owned()));
}

#[test]
fn the_split_sends_stock_copies_to_the_stock_engine_and_marked_ones_on() {
    let root = TempDir::new("stock-shards-split");
    let split = Split {
        marked: Arc::new(NoBucket),
        stock: Arc::new(shards(&root)),
    };
    let unmarked = state();
    let stock = assigned(true, "new shard recovery", "a0");
    split.open(&unmarked, &stock).unwrap();
    assert!(split.stock.slot(&stock.shard).is_some());
    // Writes and reads of the stock copy reach it through the split.
    assert_eq!(bulk(&split, vec![index("1", 1)]), vec![(0, true, None)]);
    assert!(found(&split, "1").is_some());
    split.close(&stock.shard);
    assert!(split.stock.slot(&stock.shard).is_none());
    // The same index marked for a storage mode goes to the serverless engines.
    let mut marked = unmarked;
    let mut metadata =
        std::sync::Arc::unwrap_or_clone(marked.metadata.indices.get(INDEX).unwrap().clone());
    metadata.settings.0.insert(
        "index.routing.allocation.require.oss_storage_hybrid".to_owned(),
        oss_stock_cluster_state::SettingValue::String("true".to_owned()),
    );
    marked
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), metadata);
    let other = assigned(true, "new shard recovery", "a1");
    assert_eq!(
        split.open(&marked, &other),
        Err(super::super::data_plane::NO_BUCKET.to_owned())
    );
    assert!(split.stock.slot(&other.shard).is_none());
}

#[test]
fn a_primary_dropped_without_a_flush_replays_its_translog() {
    let root = TempDir::new("stock-shards-replay");
    let engine = shards(&root);
    engine
        .open(&state(), &assigned(true, "new shard recovery", "a0"))
        .unwrap();
    bulk(&engine, vec![index("1", 1), index("2", 2)]);
    drop(engine);
    let again = shards(&root);
    again
        .open(&state(), &assigned(true, "existing store recovery", "a0"))
        .unwrap();
    assert_eq!(found(&again, "2").as_deref(), Some(r#"{"n":2}"#));
}

#[test]
fn a_new_field_waits_for_the_cluster_mapping() {
    let root = TempDir::new("stock-shards-growth");
    let engine = StockShards::new(
        root.path().join("stock"),
        "rust-1".into(),
        Arc::new(Holds(false)),
        idle_recoveries(),
    );
    engine
        .open(&state(), &assigned(true, "new shard recovery", "a0"))
        .unwrap();
    let mut fresh = index("1", 1);
    fresh.source = r#"{"a_field_nobody_mapped":1}"#.into();
    let answers = bulk(&engine, vec![fresh, index("2", 2)]);
    let first = answers[0].2.as_deref().unwrap_or_default();
    assert!(first.starts_with(GROWTH_MARK), "{answers:?}");
    assert_eq!(answers[0].0, -2, "no sequence number");
    // The group's later write waits behind it.
    assert_eq!(answers[1].2.as_deref(), Some(DEFERRED_MARK));
}

#[test]
fn the_split_leaves_every_call_for_a_copy_it_does_not_hold_to_the_serverless_engines() {
    use super::super::data_plane::echo::{ALL, Echo, assert_forwards, state_and_copy};
    let root = TempDir::new("stock-shards-split-forward");
    let echo = Arc::new(Echo::default());
    let split = Split {
        marked: Arc::clone(&echo) as Arc<dyn Engine>,
        stock: Arc::new(shards(&root)),
    };
    let (mut state, assigned) = state_and_copy();
    let mut metadata =
        std::sync::Arc::unwrap_or_clone(state.metadata.indices.get(INDEX).unwrap().clone());
    metadata.settings.0.insert(
        "index.routing.allocation.require.oss_storage_ebs".to_owned(),
        oss_stock_cluster_state::SettingValue::String("true".to_owned()),
    );
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), metadata);
    assert_forwards(&split, &echo, (&state, &assigned), &ALL);
    assert!(split.stock.slot(&assigned.shard).is_none());
}

#[test]
fn an_externally_versioned_write_needs_a_higher_version_or_an_equal_one_with_gte() {
    use oss_transport::actions::write::Versioned;
    let root = TempDir::new("stock-shards-external");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    let versioned = |n: i32, version: Versioned| BulkOperation {
        version: Some(version),
        ..index("1", n)
    };
    let first = answered(&engine, vec![versioned(1, Versioned::External(5))]);
    assert_eq!(first[0], (0, true, false, None));
    let lower = answered(&engine, vec![versioned(2, Versioned::External(4))]);
    assert!(
        lower[0]
            .3
            .as_deref()
            .is_some_and(|f| f.contains("version conflict")),
        "{lower:?}"
    );
    let equal = answered(&engine, vec![versioned(3, Versioned::External(5))]);
    assert!(
        equal[0].3.is_some(),
        "external needs a higher one: {equal:?}"
    );
    let gte = answered(&engine, vec![versioned(4, Versioned::ExternalGte(5))]);
    assert_eq!(gte[0].3, None, "external_gte takes an equal one");
    assert_eq!(found(&engine, "1").as_deref(), Some(r#"{"n":4}"#));
}

// docs/specs/stock-write-path AC-4: one bulk mixing a delete, a routed
// source, a create and a source that grows the mapping midway answers and
// stores as the same operations sent one bulk each.
#[test]
fn a_mixed_bulk_read_ahead_answers_as_its_operations_one_by_one() {
    let ops = || {
        let mut routed = index("r", 3);
        routed.routing = Some("x".into());
        let mut grows = index("g", 4);
        grows.source = r#"{"n":4,"grown":"yes"}"#.into();
        let mut create = index("c", 5);
        create.require_absent = true;
        let delete = BulkOperation {
            id: "1".into(),
            deletion: true,
            if_seq_no: -2,
            ..BulkOperation::default()
        };
        vec![
            index("1", 1),
            index("2", 2),
            routed,
            grows,
            index("3", 6),
            create,
            delete,
        ]
    };
    let (r1, r2) = (
        TempDir::new("stock-mixed-one"),
        TempDir::new("stock-mixed-each"),
    );
    let (together, each) = (shards(&r1), shards(&r2));
    let copy = assigned(true, "new shard recovery", "a0");
    together.open(&state(), &copy).unwrap();
    each.open(&state(), &copy).unwrap();
    let one = answered(&together, ops());
    let many: Vec<_> = ops()
        .into_iter()
        .flat_map(|op| answered(&each, vec![op]))
        .collect();
    assert_eq!(one, many);
    assert!(one.iter().all(|o| o.3.is_none()), "{one:?}");
    for id in ["1", "2", "r", "g", "3", "c"] {
        assert_eq!(found(&together, id), found(&each, id), "{id}");
    }
    assert_eq!(
        found(&together, "g").as_deref(),
        Some(r#"{"n":4,"grown":"yes"}"#)
    );
}

#[test]
fn only_unrouted_sources_want_a_plan_and_the_read_stops_at_its_byte_bound() {
    use super::read_ahead::{READ_AHEAD_BYTES, read, wanted};
    let mut routed = index("r", 1);
    routed.routing = Some("x".into());
    let delete = BulkOperation {
        id: "d".into(),
        deletion: true,
        ..BulkOperation::default()
    };
    assert!(!wanted(&[routed.clone(), delete.clone()]));
    assert!(wanted(&[routed.clone(), index("1", 1)]));

    let root = TempDir::new("stock-read-ahead");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    bulk(&engine, vec![index("0", 0)]);
    let held = engine.slot(&copy.shard).unwrap();
    let plan = held.lock().unwrap().with(|s| s.fast_plan()).flatten();
    assert!(plan.is_some(), "a plan once a document numbered the fields");
    let mut big = index("big", 0);
    big.source = format!(r#"{{"n":1,"pad":"{}"}}"#, "p".repeat(READ_AHEAD_BYTES / 2)).into();
    let ops = [
        index("1", 1),
        routed,
        delete,
        big.clone(),
        big,
        index("2", 2),
    ];
    let got: Vec<bool> = read(plan.as_ref(), &ops)
        .iter()
        .map(Option::is_some)
        .collect();
    // The second big source passes the bound: it and every later source are
    // read in place.
    assert_eq!(got, [true, false, false, false, false, false]);
    assert!(read(None, &ops).iter().all(Option::is_none));
}
