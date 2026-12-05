//! Refusing document explanations must not execute or warm unsupported vectors.
//! Own process: vector warm advice and query counters are process-global.

use std::sync::Arc;

use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, Emulator, PooledStore, S3Op, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::{ShardFiles, dsl::parse_chunks, explain_api::explain_id, open_located_with};
use oss_reader::{knn::stats, prefetch::OpenPrefetch, vector_warm};
use oss_testkit::index::{Spec, blobs, doc_id};

struct WarmAdvice(bool);
impl Drop for WarmAdvice {
    fn drop(&mut self) {
        vector_warm::set_at_open(self.0);
    }
}

#[test]
fn unsupported_vector_explanations_never_prepare_a_query_or_fetch_vector_bytes() {
    let _warm = WarmAdvice(vector_warm::at_open());
    vector_warm::set_at_open(false);
    let budget = MemoryBudget::new(
        &BudgetConfig::new(8 << 20)
            .with_pool(Pool::Transport, 8 << 20)
            .expect("pool"),
    );
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 16).expect("buffers");
    let store = Arc::new(PooledStore::new(Emulator::new(32 << 20, 1), buffers));
    let spec = Spec::new("kn", 512)
        .segments_of(256)
        .with_vectors(VectorSimilarityFunction::Euclidean);
    for (key, bytes) in blobs("", &spec) {
        store
            .put(&key, &mut SliceSource::new(&bytes))
            .expect("fixture");
    }
    let cache = Arc::new(
        PageCache::new(PageCacheConfig {
            page_size: 4096,
            download_window: Some(4096),
            ..PageCacheConfig::default()
        })
        .expect("cache"),
    );
    let (files, meta) = ShardFiles::open_with_meta(&store, "", "kn", 0).expect("files");
    let shard = open_located_with(
        Arc::clone(&store),
        cache,
        "",
        "kn",
        0,
        files,
        meta,
        &OpenPrefetch::off(),
    )
    .expect("shard");
    let lexical = parse_chunks([br#"{"query":{"match_all":{}}}"#.as_slice()]).expect("query");
    assert!(
        explain_id(&shard, "kn", (&lexical, None), &doc_id(0), None)
            .expect("lexical explanation")
            .is_some()
    );
    let top = r#"{"knn":{"v":{"vector":[1,2,3],"k":1,"method_parameters":{"ef_search":10000},"rescore":true}}}"#;
    let cases = [
        top.to_owned(),
        top.replace("true", "false"),
        format!(r#"{{"bool":{{"should":[{top}],"_name":"named"}}}}"#),
        format!(r#"{{"bool":{{"must":[{top}]}}}}"#),
        format!(r#"{{"bool":{{"filter":[{top}]}}}}"#),
        format!(r#"{{"bool":{{"must_not":[{top}]}}}}"#),
        format!(r#"{{"constant_score":{{"filter":{top}}}}}"#),
        format!(r#"{{"dis_max":{{"queries":[{top}]}}}}"#),
        format!(r#"{{"function_score":{{"query":{top},"weight":1}}}}"#),
        format!(r#"{{"nested":{{"path":"c","query":{top}}}}}"#),
        r#"{"knn":{"v":{"vector":[1,2,3],"min_score":0.1}}}"#.to_owned(),
        r#"{"script_score":{"query":{"match_all":{}},"script":{"source":"knn_score","lang":"knn","params":{"field":"v","query_value":[1,2,3],"space_type":"l2"}}}}"#.to_owned(),
    ];
    let script = parse_chunks([br#"{"query":{"script_score":{"query":{"match_all":{}},"script":{"source":"_score * 2","lang":"expression"}}}}"#.as_slice()]).expect("ordinary script");
    let error = explain_id(&shard, "kn", (&script, None), &doc_id(0), None)
        .expect_err("ordinary expression explanation remains unsupported");
    assert_eq!(error.status, 400);
    assert!(error.failure.reason.contains("range or other points query"));
    let absent =
        parse_chunks([br#"{"query":{"term":{"tag":"absent"}}}"#.as_slice()]).expect("query");
    let explanation = explain_id(&shard, "kn", (&absent, None), &doc_id(0), None)
        .expect("unmatched explanation")
        .expect("document exists");
    assert_eq!(explanation.value, 0.0);
    let before = S3Op::ALL.map(|op| store.store().meter().count(op));
    let bytes = store.store().meter().bytes_read();
    let queries = stats::snapshot();
    let percolate = r#"{"percolate":{"field":"q","document":{"tag":"t0"}}}"#;
    for query in [
        percolate.to_owned(),
        format!(r#"{{"bool":{{"should":[{top},{percolate}]}}}}"#),
    ] {
        let body = format!(r#"{{"query":{query}}}"#);
        let source = parse_chunks([body.as_bytes()]).expect("query");
        let error = explain_id(&shard, "kn", (&source, None), &doc_id(0), None)
            .expect_err("percolate refusal");
        assert_eq!(error.status, 400);
        assert_eq!(
            error.failure.reason,
            "explain of a percolate query is not supported by this node yet"
        );
        assert_eq!(stats::snapshot(), queries);
        assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), before);
        assert_eq!(store.store().meter().bytes_read(), bytes);
    }
    for query in cases {
        let body = format!(r#"{{"query":{query}}}"#);
        let source = parse_chunks([body.as_bytes()]).expect("query");
        let error = explain_id(&shard, "kn", (&source, None), &doc_id(0), None)
            .expect_err("unsupported vector explanation");
        assert_eq!(error.status, 400, "{query}: {error:?}");
        assert_eq!(error.failure.kind, "illegal_argument_exception");
        assert_eq!(
            error.failure.reason,
            "explain of a knn query is not supported by this node yet"
        );
        assert_eq!(stats::snapshot(), queries, "{query}: executed vectors");
        assert_eq!(
            S3Op::ALL.map(|op| store.store().meter().count(op)),
            before,
            "{query}: fetched vectors"
        );
        assert_eq!(
            store.store().meter().bytes_read(),
            bytes,
            "{query}: vector bytes"
        );
    }
    assert!(
        explain_id(&shard, "kn", (&lexical, None), &doc_id(0), None)
            .expect("lexical explanation still works")
            .is_some()
    );
}
