use std::io::Write;
use std::sync::Arc;

use oss_reader::kind::IndexInfo;
use oss_stock_cluster_state::metadata::{alias::CompressedXContent, parts::MappingMetadata};
use oss_stock_cluster_state::{ClusterState, SettingValue};
use oss_stock_wire::shard::{Index, ShardId};
use oss_testkit::TempDir;
use oss_transport::actions::search_shard::{Node, Query, Source, Value};
use oss_transport::actions::write::{BulkOperation, BulkRequest};
use oss_transport::exception::RemoteException;

use super::super::super::committed::Committed;
use super::super::super::data_plane::{Assigned, Engine, INDEX, test_state};
use super::super::super::placement::UUID;
use super::super::super::shard_actions::{Copy, SearchAsk, Searched};
use super::super::{StockShards, recovery::Recoveries, tests::NoStart};
use super::meta_of;

pub(crate) const MAPPING: &str =
    r#"{"_doc":{"properties":{"n":{"type":"long"},"tag":{"type":"keyword"}}}}"#;

/// `mapping` as the cluster state carries it: deflated behind stock's header.
fn compressed(mapping: &str) -> MappingMetadata {
    let mut deflater = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    deflater.write_all(mapping.as_bytes()).unwrap();
    let mut bytes = b"DFL\0".to_vec();
    bytes.extend(deflater.finish().unwrap());
    MappingMetadata {
        type_name: "_doc".into(),
        source: CompressedXContent { crc32: 0, bytes },
        routing_required: false,
    }
}

/// The recorded state with `logs` mapped as `mapping` and `settings` set.
pub(in super::super) fn state(mapping: &str, settings: &[(&str, &str)]) -> ClusterState {
    let mut state = test_state(1, "rust-1", &[]);
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    index.mappings = oss_stock_cluster_state::Map::new();
    index.mappings.insert("_doc".into(), compressed(mapping));
    for (key, value) in settings {
        index
            .settings
            .0
            .insert((*key).into(), SettingValue::String((*value).into()));
    }
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state
}

pub(in super::super) struct Member {
    _root: TempDir,
    committed: Arc<Committed>,
    pub(in super::super) stock: Arc<StockShards>,
    shard: ShardId,
}

/// A member holding the only copy of `logs` shard 0 as primary, the state
/// `state` applied.
pub(in super::super) fn member(name: &str, state: ClusterState) -> Member {
    let root = TempDir::new(name);
    let committed = Arc::new(Committed::default());
    let recoveries = Arc::new(Recoveries::new(
        Arc::clone(&committed),
        "rust-1".into(),
        (Arc::new(NoStart), Arc::new(super::super::peers::NoPeers)),
    ));
    let stock = Arc::new(StockShards::new(
        root.path().join("stock"),
        "rust-1".into(),
        Arc::new(super::super::tests::Holds(true)),
        recoveries,
    ));
    let uuid = state
        .metadata
        .indices
        .get(INDEX)
        .unwrap()
        .settings
        .get(UUID)
        .unwrap()
        .to_owned();
    let shard = ShardId {
        index: Index {
            name: INDEX.into(),
            uuid,
        },
        id: 0,
    };
    let copy = Assigned {
        shard: shard.clone(),
        copy: Copy {
            allocation_id: "a0".into(),
            primary: true,
            primary_term: 1,
        },
        initializing: true,
        relocation_target: false,
        recovery: "new shard recovery",
        closed: false,
    };
    stock.open(&state, &copy).unwrap();
    committed.applied(Arc::new(state));
    Member {
        _root: root,
        committed,
        stock,
        shard,
    }
}

pub(in super::super) fn write(member: &Member, docs: &[(&str, i64, &str)]) {
    let operations = docs
        .iter()
        .map(|(id, n, tag)| BulkOperation {
            id: (*id).into(),
            source: format!(r#"{{"n":{n},"tag":"{tag}"}}"#).into(),
            if_seq_no: -2,
            ..BulkOperation::default()
        })
        .collect();
    let answer = Engine::bulk(
        member.stock.as_ref(),
        BulkRequest {
            index: INDEX.into(),
            shard: 0,
            operations,
            ..BulkRequest::default()
        },
    )
    .unwrap();
    assert!(answer.outcomes.iter().all(|o| o.failure.is_none()));
}

pub(in super::super) fn source(query: Option<Query>, size: i32) -> Source {
    Source {
        query: query.map(|query| Node {
            query,
            boost: 1.0,
            name: None,
        }),
        from: 0,
        size,
        min_score: None,
        terminate_after: 0,
        timeout_millis: None,
        track_total_hits_up_to: None,
        fetch_source: None,
        aggregations: Vec::new(),
        pipelines: Vec::new(),
    }
}

pub(crate) fn run(member: &Member, source: &Source) -> Result<Arc<dyn Searched>, RemoteException> {
    Engine::search(
        member.stock.as_ref(),
        &SearchAsk {
            shard: &member.shard,
            source,
            now_millis: 0,
            sort: &[],
        },
    )
}

/// The total and the ids of every hit, sorted.
pub(in super::super) fn hits(member: &Member, query: Option<Query>) -> (u64, Vec<String>) {
    let answer = run(member, &source(query, 10)).unwrap();
    let positions: Vec<usize> = (0..answer.top().scores.len()).collect();
    let mut ids: Vec<String> = answer
        .rows(&positions)
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    ids.sort();
    (answer.top().total, ids)
}

pub(in super::super) fn term(field: &str, value: Value) -> Option<Query> {
    Some(Query::Term {
        field: field.into(),
        value,
        case_insensitive: false,
    })
}

#[test]
fn a_held_copy_answers_queries_over_its_last_refresh() {
    let member = member(
        "stock-search-query",
        state(MAPPING, &[("index.refresh_interval", "-1")]),
    );
    write(&member, &[("1", 1, "a"), ("2", 2, "b"), ("3", 3, "a")]);
    // At -1 a search refreshes nothing: the writes wait for a refresh.
    assert_eq!(hits(&member, None), (0, vec![]));
    Engine::refresh(member.stock.as_ref(), &member.shard).unwrap();
    assert_eq!(
        hits(&member, None),
        (3, vec!["1".into(), "2".into(), "3".into()])
    );
    assert_eq!(
        hits(&member, term("tag", Value::Str("a".into()))),
        (2, vec!["1".into(), "3".into()])
    );
    assert_eq!(
        hits(&member, term("n", Value::Long(2))),
        (1, vec!["2".into()])
    );
    // The rows carry each hit's source; a smaller window keeps the total.
    let answer = run(&member, &source(term("n", Value::Long(3)), 1)).unwrap();
    let rows = answer.rows(&[0]).unwrap();
    assert_eq!(&*rows[0].source, br#"{"n":3,"tag":"a"}"#.as_slice());
    let answer = run(&member, &source(None, 1)).unwrap();
    assert_eq!((answer.top().total, answer.top().scores.len()), (3, 1));
    let mut uncounted = source(None, 1);
    uncounted.track_total_hits_up_to = Some(-1);
    let top = run(&member, &uncounted).unwrap().top().clone();
    assert_eq!((top.total, top.exact, top.scores.len()), (0, false, 1));
    assert!(answer.bytes() > 0, "the rows kept are counted");
    // A delete leaves the hits once refreshed.
    let delete = BulkOperation {
        id: "1".into(),
        deletion: true,
        if_seq_no: -2,
        ..BulkOperation::default()
    };
    Engine::bulk(
        member.stock.as_ref(),
        BulkRequest {
            index: INDEX.into(),
            shard: 0,
            operations: vec![delete],
            refresh: true,
            ..BulkRequest::default()
        },
    )
    .unwrap();
    assert_eq!(hits(&member, None), (2, vec!["2".into(), "3".into()]));
}

#[test]
fn a_search_refreshes_a_copy_whose_interval_passed() {
    let member = member(
        "stock-search-interval",
        state(MAPPING, &[("index.refresh_interval", "1ms")]),
    );
    write(&member, &[("1", 1, "a")]);
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(hits(&member, None), (1, vec!["1".into()]));
    // Within its interval a search refreshes nothing.
    let member = self::member(
        "stock-search-within",
        state(MAPPING, &[("index.refresh_interval", "1m")]),
    );
    assert_eq!(
        hits(&member, None),
        (0, vec![]),
        "the first search refreshes"
    );
    write(&member, &[("1", 1, "a")]);
    assert_eq!(hits(&member, None), (0, vec![]), "within the minute");
}

#[test]
fn the_refresh_interval_reads_as_stock_writes_it() {
    use std::time::Duration;
    assert_eq!(super::refresh_every(None), Some(Duration::from_secs(1)));
    assert_eq!(super::refresh_every(Some("-1")), None);
    assert_eq!(super::refresh_every(Some(" -1 ")), None);
    assert_eq!(
        super::refresh_every(Some("500ms")),
        Some(Duration::from_millis(500))
    );
    assert_eq!(
        super::refresh_every(Some("2h")),
        Some(Duration::from_secs(7_200))
    );
    assert_eq!(super::refresh_every(Some("0")), Some(Duration::ZERO));
    assert_eq!(
        super::refresh_every(Some("soon")),
        Some(Duration::from_secs(1))
    );
}

#[test]
fn a_search_sorted_by_a_field_answers_in_its_order_with_its_values() {
    use oss_transport::actions::search_shard::hit_options::{FieldSort, Sort, SortOrder};
    let member = member(
        "stock-search-sorted",
        state(MAPPING, &[("index.refresh_interval", "-1")]),
    );
    write(&member, &[("1", 10, "a"), ("2", 30, "b"), ("3", 20, "a")]);
    Engine::refresh(member.stock.as_ref(), &member.shard).unwrap();
    let sort = [Sort::Field(FieldSort {
        field: "n".into(),
        missing: Value::Null,
        order: Some(SortOrder::Desc),
        mode: None,
        unmapped_type: None,
        numeric_type: None,
    })];
    let source = source(None, 10);
    let answer = Engine::search(
        member.stock.as_ref(),
        &SearchAsk {
            shard: &member.shard,
            source: &source,
            now_millis: 0,
            sort: &sort,
        },
    )
    .unwrap();
    let ids: Vec<String> = answer
        .rows(&[0, 1, 2])
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(ids, vec!["2", "3", "1"]);
    let sorted = answer.top().sorted.as_ref().expect("sort values");
    assert_eq!(sorted.values.len(), 3);
    assert!(
        answer.top().scores.iter().all(|s| s.is_nan()),
        "no scores when sorted"
    );
}

#[test]
fn an_engine_that_fails_shuts_the_copy_and_searches_go_elsewhere() {
    let member = member(
        "stock-search-failed",
        state(MAPPING, &[("index.refresh_interval", "1ms")]),
    );
    write(&member, &[("1", 1, "a")]);
    // The copy's index directory gone, its next commit fails the engine.
    let index = member
        ._root
        .path()
        .join("stock")
        .join(&member.shard.index.uuid)
        .join("0")
        .join("index");
    std::fs::remove_dir_all(&index).unwrap();
    std::fs::write(&index, b"not a directory").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let failed = run(&member, &source(None, 10))
        .err()
        .expect("the refresh fails");
    assert!(
        !format!("{failed:?}").contains("no such shard"),
        "{failed:?}"
    );
    assert!(
        member.stock.slot(&member.shard).is_none(),
        "the copy is let go"
    );
    let after = run(&member, &source(None, 10)).err().expect("not held");
    assert!(format!("{after:?}").contains("no such shard"), "{after:?}");
}

#[test]
fn the_view_is_kept_until_a_refresh_or_a_metadata_change() {
    let member = member(
        "stock-search-view",
        state(MAPPING, &[("index.refresh_interval", "-1")]),
    );
    let slot = member.stock.slot(&member.shard).unwrap();
    let view = |slot: &std::sync::Mutex<super::super::slot::Slot>| {
        let _ = member.stock.view(&member.shard).unwrap();
        Arc::clone(&slot.lock().unwrap().view.as_ref().unwrap().shard)
    };
    let first = view(&slot);
    assert!(Arc::ptr_eq(&first, &view(&slot)), "the same reader is kept");
    write(&member, &[("1", 1, "a")]);
    Engine::refresh(member.stock.as_ref(), &member.shard).unwrap();
    let refreshed = view(&slot);
    assert!(
        !Arc::ptr_eq(&first, &refreshed),
        "a refresh opens a new view"
    );
    // A mapping that moved is read again over the same reader.
    let mut moved = state(
        r#"{"_doc":{"properties":{"n":{"type":"long"},"tag":{"type":"keyword"},"m":{"type":"long"}}}}"#,
        &[("index.refresh_interval", "-1")],
    );
    let mut index = std::sync::Arc::unwrap_or_clone(moved.metadata.indices.remove(INDEX).unwrap());
    index.mapping_version += 1;
    moved
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    member.committed.applied(Arc::new(moved));
    let remapped = view(&slot);
    assert!(!Arc::ptr_eq(&refreshed, &remapped));
    assert!(remapped.meta.mapping().json().contains(r#""m""#));
    // Settings that moved alone are read again too.
    let mut set = state(
        MAPPING,
        &[("index.refresh_interval", "-1"), ("index.knn", "true")],
    );
    let mut index = std::sync::Arc::unwrap_or_clone(set.metadata.indices.remove(INDEX).unwrap());
    index.settings_version += 1;
    set.metadata.indices.insert_shared(INDEX.to_owned(), index);
    member.committed.applied(Arc::new(set));
    let reset = view(&slot);
    assert!(!Arc::ptr_eq(&remapped, &reset));
    assert_eq!(reset.meta.settings().value("index.knn"), Some("true"));
}

#[test]
fn a_copy_not_held_or_not_in_the_state_is_not_found() {
    let member = member("stock-search-missing", state(MAPPING, &[]));
    let other = ShardId {
        index: Index {
            name: INDEX.into(),
            uuid: member.shard.index.uuid.clone(),
        },
        id: 1,
    };
    let missing = member.stock.view(&other).unwrap_err();
    assert!(
        format!("{missing:?}").contains("no such shard"),
        "{missing:?}"
    );
    // The state names another incarnation of the index: not this copy's.
    let mut again = state(MAPPING, &[]);
    let mut index = std::sync::Arc::unwrap_or_clone(again.metadata.indices.remove(INDEX).unwrap());
    index
        .settings
        .0
        .insert(UUID.into(), SettingValue::String("another-uuid".into()));
    again
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    member.committed.applied(Arc::new(again));
    let other_uuid = member.stock.view(&member.shard).unwrap_err();
    assert!(
        format!("{other_uuid:?}").contains("no such shard"),
        "{other_uuid:?}"
    );
    // The applied state no longer holds the index: its copy is not searched.
    let mut gone = state(MAPPING, &[]);
    gone.metadata.indices.remove(INDEX);
    member.committed.applied(Arc::new(gone));
    let refused = member.stock.view(&member.shard).unwrap_err();
    assert!(
        format!("{refused:?}").contains("no such shard"),
        "{refused:?}"
    );
    member.stock.close(&member.shard);
    member.committed.applied(Arc::new(state(MAPPING, &[])));
    let closed = member.stock.view(&member.shard).unwrap_err();
    assert!(
        format!("{closed:?}").contains("no such shard"),
        "{closed:?}"
    );
}

#[test]
fn the_metadata_reads_the_indexs_analyzers_settings_and_vector_mode() {
    let analysed = r#"{"_doc":{"properties":{"t":{"type":"text","analyzer":"spaces"},"k":{"type":"keyword","normalizer":"lower"}}}}"#;
    let settings = [
        ("index.analysis.analyzer.spaces.type", "custom"),
        ("index.analysis.analyzer.spaces.tokenizer", "whitespace"),
        ("index.analysis.normalizer.lower.type", "custom"),
        ("index.analysis.normalizer.lower.filter", "lowercase"),
        ("index.knn", "false"),
    ];
    let state = state(analysed, &settings);
    let index = state.metadata.indices.get(INDEX).unwrap();
    let meta = meta_of(index).unwrap();
    assert_eq!(meta.uuid(), index.settings.get(UUID).unwrap());
    let names: Vec<&str> = meta.analysis().registry().unwrap().names().collect();
    assert_eq!(names, vec!["spaces"]);
    assert_eq!(meta.settings().value("index.knn"), Some("false"));
    assert!(meta.mapping().json().contains("spaces"));
    assert!(meta.mapping().exact_knn(), "index.knn false: exact");
    // Unset, a stock index builds no graphs: its vectors are searched exactly.
    let unset = self::state(MAPPING, &[]);
    assert!(
        meta_of(unset.metadata.indices.get(INDEX).unwrap())
            .unwrap()
            .mapping()
            .exact_knn()
    );
    let on = self::state(MAPPING, &[("index.knn", "true")]);
    assert!(
        !meta_of(on.metadata.indices.get(INDEX).unwrap())
            .unwrap()
            .mapping()
            .exact_knn()
    );
}
