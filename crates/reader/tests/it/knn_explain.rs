//! Fast reader-package regressions for the recorded k-NN explain contract.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, Emulator, PooledStore, S3Op, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{Hits, ShardError, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

fn shard(engine: &str) -> (OpenShard<Emulator>, Arc<PooledStore<Emulator>>) {
    let spec = Spec::new("knn-explain", 3).with_vectors(VectorSimilarityFunction::Euclidean);
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = Arc::new(PooledStore::new(Emulator::new(64 << 20, 1), buffers));
    for (key, mut bytes) in blobs("", &spec) {
        if key == format!("indices/{}", spec.name) {
            // Only change the descriptor's historical engine label. The native
            // Lucene files are untouched; this is not native Faiss interchange.
            let mut record: serde_json::Value =
                serde_json::from_slice(&bytes[8..]).expect("record");
            let mut mapping: serde_json::Value =
                serde_json::from_str(record["mapping"].as_str().expect("mapping")).expect("json");
            mapping["properties"]["v"]["method"]["engine"] = engine.into();
            record["mapping"] = serde_json::to_string(&mapping)
                .expect("mapping json")
                .into();
            bytes.truncate(8);
            bytes.extend(serde_json::to_vec(&record).expect("record json"));
        }
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("cache"));
    let shard = open_shard(store.clone(), cache, "", &spec.name, 0).expect("open");
    (shard, store)
}

fn run(shard: &OpenShard<Emulator>, options: &str, explain: bool) -> Result<Hits, ShardError> {
    let body = format!(
        r#"{{"explain":{explain},"query":{{"knn":{{"v":{{"vector":[0,0,0],{options}}}}}}}}}"#
    );
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

fn meter(store: &PooledStore<Emulator>) -> ([u64; 7], u64) {
    (
        S3Op::ALL.map(|op| store.store().meter().count(op)),
        store.store().meter().bytes_read(),
    )
}

#[test]
fn faiss_labelled_l2_top_k_explains_actual_scores_with_the_stock_shape() {
    let (shard, store) = shard("faiss");
    run(&shard, r#""k":3"#, false).expect("warm");
    let before = meter(&store);
    let got = run(&shard, r#""k":3"#, true).expect("explain");
    assert_eq!(got.hits.len(), 3);
    assert_eq!(got.explanations.len(), 3);
    let stock: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../fixtures/compat/knn-options/knn-faiss-search.json"
    ))
    .expect("stock fixture");
    let recorded = &stock["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|step| step["name"] == "explain true")
        .expect("explain observation")["response"]["body"]["hits"]["hits"][0]["_explanation"];
    for (i, (hit, root)) in got.hits.iter().zip(&got.explanations).enumerate() {
        assert_eq!(hit.doc as usize, i);
        // The three fixture vectors are [i,i,i], so this is an independent
        // scalar squared-L2 oracle, not a second execution of ANN search.
        let distance = 3.0 * (i * i) as f32;
        let score = 1.0 / (1.0 + distance);
        assert_eq!(hit.score, Some(score));
        assert!(root.matched);
        assert_eq!(root.value, score);
        assert_eq!(
            root.description,
            recorded["description"].as_str().expect("root")
        );
        assert_eq!(root.details.len(), 1);
        let leaf = &root.details[0];
        assert_eq!(leaf.value, score);
        assert_eq!(
            leaf.description,
            recorded["details"][0]["description"]
                .as_str()
                .expect("leaf")
        );
        assert_eq!(leaf.details.len(), 1);
        assert_eq!(leaf.details[0].value, distance);
        assert_eq!(
            leaf.details[0].description,
            recorded["details"][0]["details"][0]["description"]
                .as_str()
                .expect("raw")
        );
        assert!(leaf.details[0].details.is_empty());
    }
    assert_eq!(
        meter(&store),
        before,
        "warm explain adds no object-store work"
    );
}

#[test]
fn unrecorded_explain_shapes_refuse_instead_of_reusing_the_faiss_top_k_tree() {
    for (engine, options) in [
        ("faiss", r#""k":3,"filter":{"term":{"tag":"t0"}}"#),
        ("faiss", r#""k":3,"boost":2"#),
        ("faiss", r#""max_distance":64"#),
        ("lucene", r#""k":3"#),
    ] {
        let (shard, store) = shard(engine);
        run(&shard, options, false).expect("ordinary search works");
        let before = meter(&store);
        let error = run(&shard, options, true).expect_err("unsupported explanation");
        assert_eq!(error.status, 400, "{engine}: {options}");
        assert_eq!(error.failure.kind, "illegal_argument_exception");
        assert!(error.failure.reason.contains("explain of"), "{error:?}");
        assert!(error.failure.reason.contains("not supported"), "{error:?}");
        assert_eq!(meter(&store), before, "refusal adds no object-store work");
    }
}
