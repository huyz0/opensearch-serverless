//! Reader-package admission checks over unchanged native float-vector files.
//! One test keeps process-wide execution counters isolated under both runners.

// ARITH: the fixture has forty three-dimensional vectors with small whole values.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, Emulator, PooledStore, S3Op, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::{SearchSource, parse_chunks};
use oss_reader::search::{Hits, ShardError, hits_bytes, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs, doc_vector};
use serde_json::{Value, json};

const DOCS: usize = 40;

fn shard(
    engine: Option<&str>,
    typed_float: bool,
) -> (OpenShard<Emulator>, Arc<PooledStore<Emulator>>) {
    let budget = MemoryBudget::new(
        &BudgetConfig::new(4 << 20)
            .with_pool(Pool::Transport, 4 << 20)
            .unwrap(),
    );
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).unwrap();
    let store = Arc::new(PooledStore::new(Emulator::new(64 << 20, 1), buffers));
    let spec = Spec::new("knn-admission", DOCS)
        .segments_of(15)
        .with_vectors(VectorSimilarityFunction::Euclidean);
    for (key, mut bytes) in blobs("", &spec) {
        if key == format!("indices/{}", spec.name) {
            // Historical labels are descriptor-only fixtures. The codec bytes
            // remain native Lucene; no fresh Faiss create or interchange claim.
            let mut record: Value = serde_json::from_slice(&bytes[8..]).unwrap();
            let mut mapping: Value =
                serde_json::from_str(record["mapping"].as_str().unwrap()).unwrap();
            let field = &mut mapping["properties"]["v"];
            match engine {
                Some(engine) => field["method"]["engine"] = engine.into(),
                None => {
                    field["method"].as_object_mut().unwrap().remove("engine");
                }
            }
            if typed_float {
                field["data_type"] = "float".into();
            }
            record["mapping"] = serde_json::to_string(&mapping).unwrap().into();
            bytes.truncate(8);
            bytes.extend(serde_json::to_vec(&record).unwrap());
        }
        store.put(&key, &mut SliceSource::new(&bytes)).unwrap();
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).unwrap());
    let shard = open_shard(Arc::clone(&store), cache, "", &spec.name, 0).unwrap();
    (shard, store)
}

fn request(controls: &Value, vector: &[f32]) -> SearchSource {
    let mut options = json!({"vector":vector,"k":3});
    for (name, value) in controls.as_object().unwrap() {
        options[name] = value.clone();
    }
    let body = json!({"_source":false,"size":3,"query":{"knn":{"v":options}}}).to_string();
    parse_chunks([body.as_bytes()]).unwrap()
}

fn run(shard: &OpenShard<Emulator>, controls: &Value) -> Result<Hits, ShardError> {
    let source = request(controls, &[0.0; 3]);
    search(shard, "knn-admission", &source, &Analyzer::standard(None))
}

fn meter(store: &PooledStore<Emulator>) -> ([u64; 7], u64) {
    (
        S3Op::ALL.map(|op| store.store().meter().count(op)),
        store.store().meter().bytes_read(),
    )
}

fn correct_hits(hits: &Hits) {
    let score = |v: [f32; 3]| 1.0 / (1.0 + v.iter().map(|x| x * x).sum::<f32>());
    let mut expected: Vec<_> = (0..DOCS).filter_map(doc_vector).map(score).collect();
    expected.sort_by(|a, b| b.total_cmp(a));
    expected.truncate(3);
    assert_eq!(hits.total, 3);
    assert_eq!(hits.hits.len(), 3);
    assert_eq!(
        hits.hits
            .iter()
            .map(|hit| hit.score.unwrap())
            .collect::<Vec<_>>(),
        expected
    );
    for hit in &hits.hits {
        let vector = doc_vector(usize::try_from(hit.doc).unwrap()).unwrap();
        assert_eq!(hit.score, Some(score(vector)));
    }
}

// docs/specs/knn-hnsw-controls AC-1, AC-2 and AC-3
#[test]
fn stored_method_admission_preserves_untuned_search_and_refuses_unqualified_controls() {
    let controls = [
        json!({"method_parameters":{"ef_search":4}}),
        json!({"rescore":true}),
        json!({"rescore":false}),
        json!({"rescore":{"oversample_factor":2.0}}),
        json!({"method_parameters":{"ef_search":4},"rescore":true}),
    ];
    for (engine, typed_float, qualified) in [
        (Some("lucene"), false, true),
        (Some("lucene"), true, true),
        (Some("faiss"), false, false),
        (None, false, false),
    ] {
        let (shard, store) = shard(engine, typed_float);
        correct_hits(&run(&shard, &json!({})).expect("historical untuned search remains usable"));
        let plain = request(&json!({}), &[0.0; 3]);
        let tuned = request(&json!({"method_parameters":{"ef_search":4}}), &[0.0; 3]);
        let base = hits_bytes(&plain, &shard);
        if qualified {
            assert!(
                hits_bytes(&tuned, &shard) > base,
                "served controls reserve scratch"
            );
            let invalid = request(&json!({}), &[0.0; 4]);
            let invalid_tuned = request(&json!({"method_parameters":{"ef_search":4}}), &[0.0; 4]);
            assert_eq!(
                hits_bytes(&invalid_tuned, &shard),
                hits_bytes(&invalid, &shard),
                "invalid dimensions must not acquire candidate scratch"
            );
        } else {
            assert_eq!(
                hits_bytes(&tuned, &shard),
                base,
                "unqualified controls must not acquire candidate scratch"
            );
        }
        for control in &controls {
            let before = meter(&store);
            let executed = oss_reader::knn::stats::snapshot();
            if qualified {
                correct_hits(&run(&shard, control).expect("explicit Lucene float controls"));
                assert!(oss_reader::knn::stats::snapshot().queries > executed.queries);
                let executed = oss_reader::knn::stats::snapshot();
                let mut explanation = request(control, &[0.0; 3]);
                explanation.explain = true;
                let error = search(
                    &shard,
                    "knn-admission",
                    &explanation,
                    &Analyzer::standard(None),
                )
                .expect_err("controlled explanation must refuse before ANN");
                assert_eq!(error.status, 400);
                assert_eq!(error.failure.kind, "illegal_argument_exception");
                assert!(
                    error
                        .failure
                        .reason
                        .contains("[explain] with Lucene HNSW query controls")
                );
                assert_eq!(oss_reader::knn::stats::snapshot(), executed);
            } else {
                let error = run(&shard, control).expect_err("unqualified controls must refuse");
                assert_eq!(error.status, 400, "{engine:?}: {control}: {error:?}");
                assert_eq!(error.failure.kind, "query_shard_exception");
                assert_eq!(
                    error.failure.cause.as_ref().unwrap().kind,
                    "illegal_argument_exception"
                );
                assert!(
                    error
                        .failure
                        .reason
                        .contains("require explicit [lucene] full-float storage"),
                    "{engine:?}: {control}: {error:?}"
                );
                assert_eq!(oss_reader::knn::stats::snapshot(), executed);
            }
            assert_eq!(meter(&store), before, "warm admission adds no store work");
        }
    }
}
