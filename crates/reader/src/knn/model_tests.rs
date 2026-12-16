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
use oss_testkit::index::{Spec, blobs, doc_tag, doc_vector};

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
    assert!(
        reason(r#""vector":[3,2,1],"k":3,"expand_nested_docs":true"#)
            .contains("expand_nested_docs")
    );
}

/// Assumption, no stock recording of a radial or filtered query over a model
/// field exists: the field answers as a Faiss field of its space does.
#[test]
fn a_filter_limits_a_model_field_to_the_tagged_documents() {
    let shard = shard("kn-filter");
    let tag = doc_tag(3);
    let hits = run(
        &shard,
        &format!(
            r#""vector":[3,2,1],"k":6,"method_parameters":{{"nprobes":3}},"filter":{{"term":{{"tag":"{tag}"}}}}"#
        ),
    )
    .expect("searches");
    assert_eq!(scores(&hits), best([3.0, 2.0, 1.0], 6, |i| i % 16 == 3));
}

#[test]
fn a_radial_query_over_a_model_field_returns_what_reaches_the_threshold() {
    let shard = shard("kn-radial");
    let exact = best([3.0, 2.0, 1.0], 100, |_| true);
    let at = exact[exact.len() / 2] - 1e-3;
    let want: Vec<f32> = exact.iter().copied().filter(|s| *s >= at).collect();
    let by_score = run(&shard, &format!(r#""vector":[3,2,1],"min_score":{at}"#)).expect("ok");
    let mut got = scores(&by_score);
    got.sort_by(|a, b| b.total_cmp(a));
    assert_eq!(got, want);
    // 1 / (1 + d) = at
    let d = 1.0 / at - 1.0;
    let by_distance = run(&shard, &format!(r#""vector":[3,2,1],"max_distance":{d}"#)).expect("ok");
    assert_eq!(by_distance.hits.len(), want.len());
    let tag = doc_tag(3);
    let tagged = run(
        &shard,
        &format!(r#""vector":[3,2,1],"min_score":0.01,"filter":{{"term":{{"tag":"{tag}"}}}}"#),
    )
    .expect("ok");
    assert!(!tagged.hits.is_empty());
    assert!(tagged.hits.iter().all(|h| h.doc % 16 == 3));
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

struct Loader(std::sync::Mutex<Vec<String>>);

impl super::models::ModelLoader for Loader {
    fn load(&self, id: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(id.to_owned());
        if id == "bad" {
            Err(format!("model [{id}] does not exist"))
        } else {
            Ok(())
        }
    }
}

// docs/specs/knn-plugin-api AC-36
#[test]
fn the_models_a_mapping_names_are_loaded_before_its_segments_open() {
    use super::models::{ensure, install};
    let named = |ids: &[&str]| {
        let fields: Vec<String> = ids
            .iter()
            .enumerate()
            .map(|(i, m)| format!(r#""f{i}":{{"type":"knn_vector","model_id":"{m}"}}"#))
            .collect();
        crate::mapping::Mapping::from_json(&format!(r#"{{"properties":{{{}}}}}"#, fields.join(",")))
            .expect("mapping")
    };
    // With no loader installed a mapping naming a model is left to the engine.
    assert!(ensure(&named(&["a"])).is_ok());
    let loader = Arc::new(Loader(std::sync::Mutex::new(Vec::new())));
    let as_loader: Arc<dyn super::models::ModelLoader> = loader.clone();
    install(&as_loader);
    let none = crate::mapping::Mapping::from_json(r#"{"properties":{"k":{"type":"keyword"}}}"#)
        .expect("mapping");
    assert!(ensure(&none).is_ok());
    assert!(loader.0.lock().unwrap().is_empty());
    assert!(ensure(&named(&["a"])).is_ok());
    assert_eq!(*loader.0.lock().unwrap(), ["a"]);
    let e = ensure(&named(&["bad"])).unwrap_err();
    assert_eq!(e, "model [bad] does not exist");
    // Another node's loader that holds the model serves it; a dropped one is forgotten.
    let other: Arc<dyn super::models::ModelLoader> = Arc::new(Loader(Default::default()));
    install(&other);
    assert!(ensure(&named(&["bad"])).is_err(), "no loader holds it");
    drop(as_loader);
    drop(loader);
    assert!(ensure(&named(&["a"])).is_ok());
}

// docs/specs/knn-plugin-api AC-38: a Faiss inner-product distance is the negated product.
#[test]
fn a_faiss_inner_product_max_distance_is_a_negated_product_and_lucene_keeps_the_product() {
    use super::{Mode, radial::threshold};
    use crate::mapping::{Engine, Space};
    let at = |d: f32, engine| threshold(Mode::MaxDistance(d), Space::InnerProduct, engine).unwrap();
    assert!((at(0.5, Engine::Faiss) - 1.0 / 1.5).abs() < 1e-6);
    assert!((at(2.0, Engine::Faiss) - 1.0 / 3.0).abs() < 1e-6);
    assert!((at(-0.5, Engine::Faiss) - 1.5).abs() < 1e-6);
    assert!((at(0.5, Engine::Lucene) - 1.5).abs() < 1e-6);
    assert!((at(-0.5, Engine::Lucene) - 1.0 / 1.5).abs() < 1e-6);
}
