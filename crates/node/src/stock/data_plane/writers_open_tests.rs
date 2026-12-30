//! Tests of which copies a stock member's engine refuses to open, by name.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_stock_cluster_state::SettingValue;

use super::super::super::super::catalog::marker::Storage;
use super::super::super::super::shard_actions::refuse::shard_not_available;
use super::super::super::engine::Engine;
use super::super::super::support::{INDEX, test_state};
use super::{ask, config, copy, hybrid, match_all, member, searched, write};

#[test]
fn a_copy_of_an_index_the_state_does_not_mark_fails_by_name() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let plain = test_state(20, "rust-1", &[]);
    let one = member(&store, "member-1");
    let refused = one.writers.open(&plain, &copy(&plain, true)).unwrap_err();
    assert!(refused.contains("not a hybrid or ebs index"), "{refused}");
}

#[test]
fn an_ebs_copy_with_rust_nodes_in_fewer_than_three_zones_fails_saying_so() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut state = hybrid();
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    index.settings.0.remove(Storage::Hybrid.marker());
    index.settings.0.insert(
        Storage::Ebs.marker().to_owned(),
        SettingValue::String("true".into()),
    );
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    let one = member(&store, "member-1");
    let requests = store.meter().total();
    let refused = one.writers.open(&state, &copy(&state, true)).unwrap_err();
    assert!(refused.contains("at least 3 zones"), "{refused}");
    for refused in [
        one.writers.open(&state, &copy(&state, false)),
        one.writers.promote(&state, &copy(&state, true)),
    ] {
        assert!(refused.unwrap_err().contains("at least 3 zones"));
    }
    assert_eq!(
        store.meter().total(),
        requests,
        "refused before any request"
    );
}

/// The keys of `store` that end with `suffix`.
fn keys_ending(store: &Emulator, suffix: &str) -> Vec<String> {
    let mut keys = Vec::new();
    // LIST: a test's look at the emulator, once.
    store
        .list_prefix("", None, 1000, &mut |key, _| {
            if key.ends_with(suffix) {
                keys.push(key.to_owned());
            }
        })
        .unwrap();
    keys
}

#[test]
fn a_primary_held_here_and_never_published_answers_empty_and_only_it() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    let two = member(&store, "member-2");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    two.writers.open(&state, &copy(&state, false)).unwrap();
    let shard = copy(&state, true).shard;
    // As a stock primary before its first refresh: no documents, where a
    // refusal by every copy failed a Java coordinator's whole search.
    assert_eq!(searched(&one.writers, &shard), (0, vec![]));
    assert!(write(&one.writers, "a").failure.is_none());
    assert_eq!(searched(&one.writers, &shard), (0, vec![]), "not refreshed");
    // The replica's writer is elsewhere: not held here, the next copy is asked.
    let source = match_all();
    let refused = two.writers.search(&ask(&shard, &source)).err().unwrap();
    assert!(shard_not_available(&refused), "{refused:?}");
    one.writers.refresh(&shard).unwrap();
    assert_eq!(searched(&one.writers, &shard).0, 1);
    assert_eq!(searched(&two.writers, &shard).0, 1);
}

#[test]
fn a_held_shard_whose_register_went_missing_after_a_publish_is_not_empty() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    let shard = copy(&state, true).shard;
    assert!(write(&one.writers, "a").failure.is_none());
    one.writers.refresh(&shard).unwrap();
    assert_eq!(searched(&one.writers, &shard).0, 1);
    let registers = keys_ending(&store, &format!("#{}#0/manifest", shard.index.uuid));
    assert_eq!(registers.len(), 1, "{registers:?}");
    store.delete(&registers[0]).unwrap();
    one.writers.searcher.forget((INDEX, &shard.index.uuid), 0);
    let source = match_all();
    assert!(one.writers.search(&ask(&shard, &source)).is_err());
}

/// A gate that holds no addition: the cluster's mapping never names it.
struct Holds(std::sync::atomic::AtomicUsize);

impl crate::writer::GrowthGate for Holds {
    fn held(
        &self,
        _: &str,
        _: &str,
        _: &oss_writer::mapping::Mapping,
    ) -> Option<Arc<oss_writer::mapping::Mapping>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        None
    }
}

#[test]
fn a_write_bringing_a_field_the_cluster_does_not_name_waits_on_the_gate() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use oss_transport::actions::write::{BulkOperation, BulkRequest, UNASSIGNED_SEQ_NO};

    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let bucket = super::super::super::bucket::Bucket::over(
        super::config("member-1"),
        Arc::clone(&store) as Arc<dyn BlobStore>,
        ("member-1-ephemeral", "127.0.0.1:9300"),
    )
    .unwrap();
    let gate = Arc::new(Holds(AtomicUsize::new(0)));
    let holding = Arc::new(AtomicBool::new(true));
    let as_gate: Arc<dyn crate::writer::GrowthGate> = gate.clone();
    let writers = super::super::Writers::over(&bucket, (holding, Some(as_gate)), None).unwrap();
    writers.open(&state, &copy(&state, true)).unwrap();
    let write = |source: &str| {
        let mut answer = writers
            .bulk(BulkRequest {
                index: INDEX.into(),
                shard: 0,
                operations: vec![BulkOperation {
                    id: "a".into(),
                    source: source.into(),
                    if_seq_no: UNASSIGNED_SEQ_NO,
                    ..BulkOperation::default()
                }],
                ..BulkRequest::default()
            })
            .unwrap();
        answer.outcomes.remove(0)
    };
    // No new field: written, the gate never asked.
    assert!(write("{}").failure.is_none());
    assert_eq!(gate.0.load(Ordering::Relaxed), 0);
    // A new field the cluster's mapping does not name stops at the gate.
    let refused = write(r#"{"brand_new_field": 1}"#).failure.unwrap();
    assert!(
        refused.contains(oss_writer::index::GROWTH_MARK),
        "{refused}"
    );
    assert!(gate.0.load(Ordering::Relaxed) >= 1);
}

#[test]
fn the_writers_pipeline_a_shards_groups_as_a_serverless_writer_does() {
    // At depth 1 a group holds its shard's slot lock across the log wait,
    // so concurrent bulks to one shard each wait a whole log window in turn.
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let one = member(&store, "member-1");
    let configured = usize::try_from(config("member-1").write_pipeline_depth).unwrap();
    assert!(configured > 1, "the default depth pipelines: {configured}");
    assert_eq!(one.writers.role.pipeline_depth(), configured);
}

#[test]
fn a_member_whose_shards_fill_their_pool_takes_only_deletes_answering_the_rest_429() {
    use oss_transport::actions::write::{BulkOperation, BulkRequest, UNASSIGNED_SEQ_NO};
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    assert!(write(&one.writers, "a").failure.is_none());
    let pool = oss_mem::Pool::WriterShards;
    let mut filled = one.writers.budget.empty(pool);
    filled.charge_past_limit(one.writers.budget.limit(pool));
    let bulk = |deletion: bool| BulkRequest {
        index: INDEX.into(),
        shard: 0,
        operations: vec![BulkOperation {
            id: "a".into(),
            source: if deletion { "".into() } else { "{}".into() },
            deletion,
            if_seq_no: UNASSIGNED_SEQ_NO,
            ..BulkOperation::default()
        }],
        ..BulkRequest::default()
    };
    let refused = one.writers.bulk(bulk(false)).unwrap_err();
    assert_eq!(refused.http_status(), 429, "{refused:?}");
    let deleted = one.writers.bulk(bulk(true)).unwrap();
    assert!(deleted.outcomes[0].failure.is_none(), "{deleted:?}");
    drop(filled);
    assert!(write(&one.writers, "b").failure.is_none(), "writes resume");
}

#[test]
fn a_copy_of_a_deleted_index_is_let_go_of_publishing_nothing_and_owing_no_close() {
    use oss_blob::S3Op;
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    assert!(write(&one.writers, "a").failure.is_none());
    let shard = copy(&state, true).shard;
    // A close that cannot publish is owed and tried again later.
    store.fail_next(S3Op::Put, 1_000);
    one.writers.close(&shard);
    assert_eq!(super::super::lock(&one.writers.closing).len(), 1, "owed");
    store.fail_next(S3Op::Put, 0);
    let puts = store.meter().count(S3Op::Put);
    one.writers.drop_deleted(&shard);
    assert!(
        super::super::lock(&one.writers.closing).is_empty(),
        "no close owed"
    );
    assert!(!super::held(&one.writers, &state), "let go of");
    one.writers
        .tidy_at(std::time::Instant::now() + std::time::Duration::from_secs(120));
    assert_eq!(store.meter().count(S3Op::Put), puts, "nothing published");
}

#[test]
fn a_close_owed_from_an_earlier_state_is_forgotten_once_its_index_is_deleted() {
    use oss_blob::S3Op;
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    assert!(write(&one.writers, "a").failure.is_none());
    // The copy moved away: its close cannot publish and is owed, and the
    // ledger no longer holds it, so no drop is planned for it.
    store.fail_next(S3Op::Put, 1_000);
    one.writers.close(&copy(&state, true).shard);
    assert_eq!(super::super::lock(&one.writers.closing).len(), 1, "owed");
    store.fail_next(S3Op::Put, 0);
    // A state that merely lacks the index keeps the close owed.
    one.writers
        .forget_deleted(&super::super::super::support::without_logs(
            state.clone(),
            30,
            false,
        ));
    assert_eq!(
        super::super::lock(&one.writers.closing).len(),
        1,
        "still owed"
    );
    let puts = store.meter().count(S3Op::Put);
    one.writers
        .forget_deleted(&super::super::super::support::without_logs(
            state.clone(),
            31,
            true,
        ));
    assert!(
        super::super::lock(&one.writers.closing).is_empty(),
        "forgotten"
    );
    assert!(!super::held(&one.writers, &state), "let go of");
    one.writers
        .tidy_at(std::time::Instant::now() + std::time::Duration::from_secs(120));
    assert_eq!(store.meter().count(S3Op::Put), puts, "nothing published");
}
