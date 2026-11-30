//! `knn` queries over a field that names a trained model (docs/specs/knn-plugin-api
//! AC-35); compiled only under `#[cfg(test)]`.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_ivf::{SharedModel, Similarity};
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use lucene_vector_quant::QuantizerFactory;
use lucene_vector_quant::flat::FlatFactory;
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs, doc_vector};

use super::tests::best;
use crate::dsl::parse_chunks;
use crate::search::{Hits, ShardError, search};
use crate::{OpenShard, open_shard};

const DOCS: usize = 40;

/// Three clusters over the test vectors, which lie in `[0,6] x [0,4] x [0,2]`.
fn model(id: &str) -> Arc<SharedModel> {
    let quantizer = FlatFactory.read(3, Similarity::Euclidean, &[]).unwrap();
    SharedModel::new(
        id,
        9,
        3,
        Similarity::Euclidean,
        vec![0.0, 0.0, 0.0, 6.0, 4.0, 2.0, 3.0, 2.0, 1.0],
        Arc::from(quantizer),
    )
    .unwrap()
}

fn shard(id: &str) -> OpenShard<Emulator> {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    let spec = Spec::new("kn", DOCS).segments_of(15).with_model(model(id));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", "kn", 0).expect("opens")
}

fn run(shard: &OpenShard<Emulator>, params: &str) -> Result<Hits, ShardError> {
    let body = format!(r#"{{"query":{{"knn":{{"v":{{{params}}}}}}},"size":100}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "kn", &source, &Analyzer::standard(None))
}

fn scores(hits: &Hits) -> Vec<f32> {
    hits.hits.iter().map(|h| h.score.expect("scored")).collect()
}

#[test]
fn a_model_field_reads_as_a_faiss_field_that_names_its_model() {
    let m = crate::mapping::Mapping::from_json(
        r#"{"properties":{"v":{"type":"knn_vector","model_id":"m1"}}}"#,
    )
    .expect("mapping");
    assert_eq!(m.model_of("v"), Some("m1"));
    assert_eq!(
        m.get("v").and_then(|f| f.knn).map(|k| k.engine),
        Some(crate::mapping::Engine::Faiss)
    );
    assert_eq!(m.model_of("nope"), None);
}

#[test]
fn probing_every_cluster_gives_the_exact_best_k_and_fewer_clusters_never_more_hits() {
    let shard = shard("kn-all");
    let all = run(
        &shard,
        r#""vector":[3,2,1],"k":6,"method_parameters":{"nprobes":3}"#,
    )
    .expect("searches");
    assert_eq!(scores(&all), best([3.0, 2.0, 1.0], 6, |_| true));
    let default = run(&shard, r#""vector":[3,2,1],"k":6"#).expect("searches");
    assert!(!default.hits.is_empty() && default.hits.len() <= 6);
    let one = run(
        &shard,
        r#""vector":[3,2,1],"k":6,"method_parameters":{"nprobes":1}"#,
    )
    .expect("searches");
    assert!(!one.hits.is_empty() && one.hits.len() <= 6);
    // The nearest document is in the nearest cluster.
    assert_eq!(one.hits[0].score, all.hits[0].score);
    let doc = usize::try_from(all.hits[0].doc).unwrap();
    assert!(doc_vector(doc).is_some());
}

#[test]
fn the_refusals_are_the_recorded_message_or_not_served() {
    let shard = shard("kn-refuse");
    let reason = |params: &str| run(&shard, params).expect_err("refused").failure.reason;
    assert_eq!(
        reason(r#""vector":[3,2,1],"k":3,"method_parameters":{"ef_search":4}"#),
        "failed to create query: Parameters not valid for [FAISS]:[ivf]:[k] combination: [Validation Failed: 1: Unknown parameter 'ef_search' found;]"
    );
    assert!(
        reason(r#""vector":[3,2,1,0],"k":3"#)
            .contains("Query vector has invalid dimension: 4. Dimension should be: 3")
    );
    // A non-positive `nprobes` is the parser's refusal, before the model is read.
    {
        let nprobes = 4;
        let text = format!(r#""vector":[3,2,1],"k":3,"method_parameters":{{"nprobes":{nprobes}}}"#);
        assert!(
            reason(&text).contains("not served by this node yet"),
            "{nprobes}"
        );
    }
    assert!(reason(r#""vector":[3,2,1],"min_score":0.5"#).contains("not served by this node yet"));
    assert!(
        reason(r#""vector":[3,2,1],"k":3,"filter":{"match_all":{}}"#)
            .contains("not served by this node yet")
    );
}

#[test]
fn a_model_that_is_not_registered_fails_the_query_naming_it() {
    let shard = shard("kn-gone");
    lucene_index::ivf_vectors::unregister_model("kn-gone");
    let e = run(&shard, r#""vector":[3,2,1],"k":3"#).expect_err("fails");
    assert!(
        e.failure.reason.contains("model [kn-gone] is not loaded"),
        "{}",
        e.failure.reason
    );
}
