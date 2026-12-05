//! docs/specs/knn-hnsw-controls: REST exact scores, budgets and warm store cost.
//! Own binary because vector warming is process-global (ADR 0070).

#![cfg(feature = "reader")]

mod support;

use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, S3Op, SliceSource};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::search::{PipelineFault, PipelineSource};
use oss_node::search::{SearchService, routes};
use oss_rest::{Router, Server};
use oss_testkit::index::{Spec, doc_vector};
use serde_json::{Value, json};
use std::{net::TcpListener, sync::Arc};

struct Fuse;

impl PipelineSource for Fuse {
    fn reserve_bytes(&self) -> usize {
        0
    }
    fn resolve(
        &self,
        _: &str,
    ) -> Result<oss_reader::search_pipeline::SearchPipeline, PipelineFault> {
        oss_reader::search_pipeline::SearchPipeline::compile(
            br#"{"phase_results_processors":[{"normalization-processor":{}}]}"#,
        )
        .map_err(|e| PipelineFault::Broken(format!("{e:?}")))
    }
}

fn controlled() -> Value {
    json!({"knn":{"v":{"vector":[1,2,3],"k":3,"method_parameters":{"ef_search":10000}}}})
}

fn coordinator_refusal(reply: &support::Reply) {
    assert_eq!(reply.status, 501, "{}", reply.text());
    let body: Value = serde_json::from_str(&reply.text()).unwrap();
    assert_eq!(body["error"]["type"], "not_implemented");
    assert_eq!(
        body["error"]["reason"],
        "a [hybrid] query needs the coordinator role on this node"
    );
}

// docs/specs/knn-hnsw-controls AC-2 and AC-3
#[test]
fn hnsw_controls_reserve_hybrid_filters_and_refuse_unsupported_options_before_running() {
    oss_reader::vector_warm::set_at_open(false);
    let store = support::store();
    let spec = Spec::new("kn", 4096)
        .segments_of(2048)
        .with_vectors(VectorSimilarityFunction::Euclidean);
    let files = oss_testkit::index::blobs("", &spec);
    for index in [
        "kn",
        "faiss",
        "implicit-method",
        "implicit-engine",
        "typed-half",
        "encoded",
        "mode",
        "other-method",
    ] {
        for (key, bytes) in &files {
            let key = key
                .replace("indices/kn", &format!("indices/{index}"))
                .replace(
                    "segments/kn#kn-uuid#",
                    &format!("segments/{index}#{index}-uuid#"),
                );
            let mut bytes = bytes.clone();
            if key == format!("indices/{index}") && index != "kn" {
                let mut record: Value = serde_json::from_slice(&bytes[8..]).unwrap();
                record["name"] = json!(index);
                record["uuid"] = json!(format!("{index}-uuid"));
                let mut mapping: Value =
                    serde_json::from_str(record["mapping"].as_str().unwrap()).unwrap();
                let vector = &mut mapping["properties"]["v"];
                match index {
                    "faiss" => vector["method"]["engine"] = json!("faiss"),
                    "implicit-method" => {
                        vector.as_object_mut().unwrap().remove("method");
                    }
                    "implicit-engine" => {
                        vector["method"].as_object_mut().unwrap().remove("engine");
                    }
                    "typed-half" => vector["data_type"] = json!("half_float"),
                    "encoded" => vector["method"]["parameters"] = json!({"encoder":{"name":"sq"}}),
                    "mode" => vector["mode"] = json!("on_disk"),
                    "other-method" => vector["method"]["name"] = json!("ivf"),
                    _ => unreachable!(),
                }
                record["mapping"] = json!(mapping.to_string());
                bytes.truncate(8);
                bytes.extend_from_slice(&serde_json::to_vec(&record).unwrap());
            }
            store.put(&key, &mut SliceSource::new(&bytes)).unwrap();
        }
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).unwrap());
    let serve = |limit| {
        // Match boot wiring: HTTP and shard execution share the same request pool.
        // Preserve the public low/high limits; configure the other pools separately.
        let budget = MemoryBudget::new(
            &BudgetConfig::new(96 << 20)
                .with_pool(Pool::OpenIndexes, 64 << 20)
                .unwrap()
                .with_pool(Pool::Transport, 16 << 20)
                .unwrap()
                .with_pool(Pool::RequestBodies, limit)
                .unwrap(),
        );
        let service = Arc::new(SearchService::new(
            Arc::clone(&store),
            Arc::clone(&cache),
            "",
            support::NODE,
            &budget,
        ));
        assert!(service.set_search_pipelines(
            Arc::new(Fuse),
            Arc::new(std::sync::atomic::AtomicBool::new(true))
        ));
        let config = oss_rest::ServerConfig {
            workers: 1,
            body_buffers: 1,
            body_buffer_size: 4096,
            search_queue_size: 0,
            ..support::server_config()
        };
        Server::start(
            TcpListener::bind("127.0.0.1:0").unwrap(),
            config,
            routes(Router::new(), service).unwrap(),
            &budget,
        )
        .unwrap()
    };
    let small = serve(256 << 10);
    let large = serve(16 << 20);
    let malformed = serve(1 << 20);
    let call = |server: &Server, body: Value| {
        support::request(
            server.local_addr(),
            "POST",
            "/kn/_search",
            Some(body.to_string().as_bytes()),
        )
    };
    let plain = call(&small, json!({"size":1,"query":{"term":{"tag":"t0"}}}));
    assert_eq!(plain.status, 200, "{}", plain.text());
    let warm_large = call(&large, json!({"size":1,"query":{"term":{"tag":"t0"}}}));
    assert_eq!(warm_large.status, 200, "{}", warm_large.text());
    let warm_malformed = call(&malformed, json!({"size":0}));
    assert_eq!(warm_malformed.status, 200, "{}", warm_malformed.text());
    let invalid = json!({"query":{"knn":{"v":{"vector":vec![0;16000],"k":3,"method_parameters":{"ef_search":10000}}}},"size":1});
    let counts = S3Op::ALL.map(|op| store.store().meter().count(op));
    let bytes = store.store().meter().bytes_read();
    let executed = oss_reader::knn::stats::snapshot();
    let refused = call(&malformed, invalid);
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(refused.text().contains("dimension"), "{}", refused.text());
    assert_eq!(oss_reader::knn::stats::snapshot(), executed);
    assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), counts);
    assert_eq!(store.store().meter().bytes_read(), bytes);
    let query = controlled();
    for body in [
        json!({"query":query,"size":3}),
        json!({"query":{"hybrid":{"queries":[{"match_all":{}},{"match_none":{}}],"filter":query}},"size":3,"search_pipeline":"fuse"}),
    ] {
        let executed = oss_reader::knn::stats::snapshot();
        let counts = S3Op::ALL.map(|op| store.store().meter().count(op));
        let bytes = store.store().meter().bytes_read();
        let reply = call(&small, body.clone());
        if !cfg!(feature = "coordinator") && body["query"].get("hybrid").is_some() {
            coordinator_refusal(&reply);
        } else {
            assert_eq!(reply.status, 429, "{body}: {}", reply.text());
            assert!(
                reply.text().contains("circuit_breaking_exception"),
                "{}",
                reply.text()
            );
        }
        assert_eq!(store.store().meter().bytes_read(), bytes);
        assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), counts);
        assert_eq!(oss_reader::knn::stats::snapshot(), executed);
    }
    for options in [
        json!({"k":3,"method_parameters":{"ef_search":10001}}),
        json!({"max_distance":5,"method_parameters":{"ef_search":50}}),
        json!({"max_distance":5,"rescore":true}),
    ] {
        let mut vector = json!({"vector":[1,2,3]});
        vector
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        let executed = oss_reader::knn::stats::snapshot();
        let counts = S3Op::ALL.map(|op| store.store().meter().count(op));
        let reply = call(&large, json!({"query":{"knn":{"v":vector}}}));
        assert_eq!(reply.status, 400, "{}", reply.text());
        assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), counts);
        assert_eq!(oss_reader::knn::stats::snapshot(), executed);
    }
    // Isolate the process-wide pre-execution oracle from shared server tests.
    for index in [
        "faiss",
        "implicit-method",
        "implicit-engine",
        "typed-half",
        "encoded",
        "mode",
        "other-method",
    ] {
        let path = format!("/{index}/_search");
        for server in [&small, &large] {
            let warm = support::request(server.local_addr(), "POST", &path, Some(br#"{"size":0}"#));
            assert_eq!(warm.status, 200, "{}", warm.text());
        }
        for options in [
            json!({"method_parameters":{"ef_search":10}}),
            json!({"method_parameters":{"ef_search":10000}}),
            json!({"rescore":false}),
            json!({"rescore":true}),
            json!({"rescore":{}}),
        ] {
            let mut vector = json!({"vector":[1,2,3],"k":3});
            vector
                .as_object_mut()
                .unwrap()
                .extend(options.as_object().unwrap().clone());
            let body = json!({"size":1,"query":{"knn":{"v":vector}}}).to_string();
            let counts = S3Op::ALL.map(|op| store.store().meter().count(op));
            let bytes = store.store().meter().bytes_read();
            let executed = oss_reader::knn::stats::snapshot();
            for server in [&small, &large] {
                let reply =
                    support::request(server.local_addr(), "POST", &path, Some(body.as_bytes()));
                assert_eq!(reply.status, 400, "{}", reply.text());
                assert!(
                    reply
                        .text()
                        .contains("require explicit [lucene] full-float storage"),
                    "{}",
                    reply.text()
                );
                assert_eq!(oss_reader::knn::stats::snapshot(), executed);
                assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), counts);
                assert_eq!(store.store().meter().bytes_read(), bytes);
            }
        }
    }
    // Explicit Lucene explanation refusals precede both ordinary and hybrid preparation.
    for options in [
        json!({"rescore":true}),
        json!({"rescore":false}),
        json!({"rescore":{}}),
        json!({"rescore":{"oversample_factor":2}}),
        json!({"method_parameters":{"ef_search":10}}),
    ] {
        let mut vector = json!({"vector":[1,2,3],"k":3});
        vector
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        let knn = json!({"knn":{"v":vector}});
        for query in [
            knn.clone(),
            json!({"bool":{"must":[knn]}}),
            json!({"hybrid":{"queries":[knn,{"match_none":{}}]}}),
        ] {
            let mut body = json!({"query":query,"explain":true,"size":1});
            if query.get("hybrid").is_some() {
                body["search_pipeline"] = json!("fuse");
            }
            let counts = S3Op::ALL.map(|op| store.store().meter().count(op));
            let bytes = store.store().meter().bytes_read();
            let executed = oss_reader::knn::stats::snapshot();
            let role_refuses = !cfg!(feature = "coordinator") && query.get("hybrid").is_some();
            let reply = call(&large, body);
            assert_eq!(
                oss_reader::knn::stats::snapshot(),
                executed,
                "explain must refuse before vector execution"
            );
            if role_refuses {
                coordinator_refusal(&reply);
            } else {
                assert_eq!(reply.status, 400, "{}", reply.text());
                assert!(
                    reply
                        .text()
                        .contains("[explain] with Lucene HNSW query controls"),
                    "{}",
                    reply.text()
                );
            }
            assert_eq!(oss_reader::knn::stats::snapshot(), executed);
            assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), counts);
            assert_eq!(store.store().meter().bytes_read(), bytes);
        }
    }
    let body = json!({"query":query,"size":100});
    let first = call(&large, body.clone());
    assert_eq!(first.status, 200, "{}", first.text());
    let decoded: Value = serde_json::from_str(&first.text()).unwrap();
    let hits = decoded["hits"]["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 3);
    for hit in hits {
        let id = usize::try_from(hit["_source"]["n"].as_u64().unwrap()).unwrap();
        let vector = doc_vector(id).expect("no missing-vector matches");
        let distance: f32 = vector
            .iter()
            .zip([1.0, 2.0, 3.0])
            .map(|(a, b)| (a - b) * (a - b))
            .sum();
        let score = hit["_score"].as_f64().unwrap() as f32;
        assert!((score - 1.0 / (1.0 + distance)).abs() < 0.000001);
    }
    if cfg!(feature = "coordinator") {
        let hybrid_body = json!({"query":{"hybrid":{"queries":[query,{"match_none":{}}]}},"size":3,"search_pipeline":"fuse"});
        let hybrid = call(&large, hybrid_body.clone());
        assert_eq!(hybrid.status, 200, "{}", hybrid.text());
        let hybrid: Value = serde_json::from_str(&hybrid.text()).unwrap();
        assert_eq!(hybrid["hits"]["hits"].as_array().unwrap().len(), 3);
        let filters = json!({"query":{"hybrid":{"queries":[{"match_all":{}},{"match_none":{}}],"filter":query}},"size":3,"search_pipeline":"fuse"});
        let executed = oss_reader::knn::stats::snapshot().queries;
        let filtered = call(&large, filters);
        assert_eq!(filtered.status, 200, "{}", filtered.text());
        assert_eq!(
            oss_reader::knn::stats::snapshot().queries,
            executed.saturating_add(2),
            "each actually prepared filter executes once and is shared with the total pass"
        );
        let counts = S3Op::ALL.map(|op| store.store().meter().count(op));
        let bytes_read = store.store().meter().bytes_read();
        let repeated_hybrid = call(&large, hybrid_body);
        assert_eq!(repeated_hybrid.status, 200, "{}", repeated_hybrid.text());
        let repeated_hybrid: Value = serde_json::from_str(&repeated_hybrid.text()).unwrap();
        assert_eq!(repeated_hybrid["hits"], hybrid["hits"]);
        assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), counts);
        assert_eq!(store.store().meter().bytes_read(), bytes_read);
    } else {
        let counts = S3Op::ALL.map(|op| store.store().meter().count(op));
        let bytes = store.store().meter().bytes_read();
        let executed = oss_reader::knn::stats::snapshot();
        for hybrid in [
            json!({"queries":[query,{"match_none":{}}]}),
            json!({"queries":[{"match_all":{}},{"match_none":{}}],"filter":query}),
        ] {
            let reply = call(
                &large,
                json!({"query":{"hybrid":hybrid},"size":3,"search_pipeline":"fuse"}),
            );
            coordinator_refusal(&reply);
            assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), counts);
            assert_eq!(store.store().meter().bytes_read(), bytes);
            assert_eq!(oss_reader::knn::stats::snapshot(), executed);
        }
    }
    let before = S3Op::ALL.map(|op| store.store().meter().count(op));
    let bytes = store.store().meter().bytes_read();
    let again = call(&large, body);
    assert_eq!(again.status, 200, "{}", again.text());
    let decoded_again: Value = serde_json::from_str(&again.text()).unwrap();
    assert_eq!(decoded_again["hits"], decoded["hits"]);
    assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), before);
    assert_eq!(store.store().meter().bytes_read(), bytes);
}
