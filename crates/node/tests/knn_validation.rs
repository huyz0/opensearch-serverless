//! docs/specs/knn-control-validation: preflight through the public REST route.
//! Own process because vector warm advice is process-global (ADR 0070).

#![cfg(feature = "reader")]

#[path = "knn_validation/effort.rs"]
mod effort;
mod support;

use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, S3Op, SliceSource};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::search::{KnnEffortSource, SearchService, knn_api, routes};
use oss_reader::vector_warm;
use oss_rest::{Router, Server};
use oss_testkit::index::Spec;
use oss_testkit::{CountingAllocator, counting_allocator};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{net::TcpListener, sync::Arc};

#[global_allocator]
static ALLOCATOR: CountingAllocator = counting_allocator();

struct WarmAdvice(bool);
impl Drop for WarmAdvice {
    fn drop(&mut self) {
        vector_warm::set_at_open(self.0);
    }
}

#[derive(Default)]
struct ObservedEffort(AtomicUsize, Option<usize>);

impl KnnEffortSource for ObservedEffort {
    fn effort(
        &self,
        _index: &str,
        _uuid: &str,
        _budget: &MemoryBudget,
    ) -> Result<Option<Option<usize>>, oss_mem::Exhausted> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(Some(self.1))
    }
}

fn radial() -> Value {
    json!({"knn":{"v":{"vector":[1,2,3],"min_score":0.1,"method_parameters":{"ef_search":10}}}})
}

fn top() -> Value {
    json!({"knn":{"v":{"vector":[1,2,3],"k":3}}})
}

#[test]
fn inline_vector_refusals_precede_warming_and_valid_filters_still_search() {
    run_preflight_fixture(false);
    run_preflight_fixture(true);
    effort::compare_effort_storage_and_reservations();
}

fn run_preflight_fixture(nested: bool) {
    let _warm = WarmAdvice(vector_warm::at_open());
    vector_warm::set_at_open(false);
    let store = support::store();
    let spec = Spec::new("kn", 4096)
        .segments_of(2048)
        .with_vectors(VectorSimilarityFunction::Euclidean);
    // The nested fixture writes real parent markers and child blocks. Its
    // existing testkit path emits no vectors; the ordinary fixture retains
    // its real graph and three-hit positive oracle.
    let spec = if nested { spec.with_nested() } else { spec };
    for (key, mut bytes) in oss_testkit::index::blobs("", &spec) {
        if key == "indices/kn" {
            let mut record: Value = serde_json::from_slice(&bytes[8..]).expect("record");
            let mut mapping: Value =
                serde_json::from_str(record["mapping"].as_str().expect("mapping")).expect("json");
            mapping["properties"]["rel"] = json!({"type":"join","relations":{"parent":"child"}});
            if nested {
                let vector = mapping["properties"]["v"].clone();
                mapping["properties"]["c"]["properties"]["v"] = vector;
            }
            record["mapping"] = Value::String(mapping.to_string());
            bytes.truncate(8);
            bytes.extend_from_slice(&serde_json::to_vec(&record).expect("record bytes"));
        }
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
    let open = MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::OpenIndexes, 64 << 20)
            .expect("pool"),
    );
    let service = Arc::new(SearchService::new(
        Arc::clone(&store),
        cache,
        "",
        support::NODE,
        &open,
    ));
    let effort = Arc::new(ObservedEffort::default());
    assert!(service.set_knn_effort_source(effort.clone()));
    let router = routes(Router::new(), Arc::clone(&service)).expect("routes");
    let router = knn_api::routes(router, &service).expect("knn stats routes");
    let budget = MemoryBudget::new(&support::budget_config());
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("listener"),
        support::server_config(),
        router,
        &budget,
    )
    .expect("server");
    let call = |query: Value| {
        let body = json!({"query":query,"size":3}).to_string();
        support::request(
            server.local_addr(),
            "POST",
            "/kn/_search",
            Some(body.as_bytes()),
        )
    };
    let query_count = || {
        let reply = support::request(server.local_addr(), "GET", "/_plugins/_knn/stats", None);
        assert_eq!(reply.status, 200, "{}", reply.text());
        let body: Value = serde_json::from_str(&reply.text()).expect("stats json");
        body["nodes"][support::NODE]["knn_query_requests"]
            .as_u64()
            .expect("query counter")
    };
    let mut outer_filter = top();
    outer_filter["knn"]["v"]["filter"] = radial();
    let mut cases = vec![
        radial(),
        json!({"bool":{"should":[top(),radial()]}}),
        json!({"bool":{"should":[top(),radial()],"_name":"early-refusal"}}),
        json!({"constant_score":{"filter":{"bool":{"should":[top(),radial()]}}}}),
        json!({"dis_max":{"queries":[top(),radial()]}}),
        json!({"bool":{"should":[top(),{"boosting":{"positive":radial(),"negative":{"match_all":{}},"negative_boost":0.5}}]}}),
        json!({"bool":{"should":[top(),{"boosting":{"positive":{"match_all":{}},"negative":radial(),"negative_boost":0.5}}]}}),
        json!({"bool":{"should":[top(),{"has_child":{"type":"child","query":radial()}}]}}),
        json!({"bool":{"should":[top(),{"has_parent":{"parent_type":"parent","query":radial()}}]}}),
        outer_filter,
        json!({"boosting":{"positive":radial(),"negative":{"match_all":{}},"negative_boost":0.5}}),
        json!({"boosting":{"positive":{"match_all":{}},"negative":radial(),"negative_boost":0.5}}),
        json!({"function_score":{"query":top(),"functions":[{"filter":radial(),"weight":1}]}}),
        json!({"function_score":{"query":radial(),"weight":1}}),
        json!({"has_child":{"type":"child","query":radial()}}),
        json!({"has_parent":{"parent_type":"parent","query":radial()}}),
        json!({"script_score":{"query":radial(),"script":{"source":"knn_score","lang":"knn","params":{"field":"v","query_value":[1,2,3],"space_type":"l2"}}}}),
    ];
    if nested {
        cases.push(json!({"bool":{"should":[top(),{"nested":{"path":"c","query":{"knn":{"c.v":radial()["knn"]["v"].clone()}}}}]}}));
    }
    let opened = call(json!({"term":{"tag":"t0"}}));
    assert_eq!(opened.status, 200, "{}", opened.text());
    let before = S3Op::ALL.map(|op| store.store().meter().count(op));
    let bytes = store.store().meter().bytes_read();
    let queries_before = query_count();
    let effort_before = effort.0.load(Ordering::Relaxed);
    if !nested {
        let mut invalid = top();
        invalid["knn"]["v"]["vector"] = json!([1, 2]);
        let inline = json!({"boosting":{
            "positive":{"knn":{"v":{"vector":[1,2,3],"min_score":0.1}}},
            "negative":{"match_all":{}},"negative_boost":0.5
        }});
        for vector in [top(), inline, invalid] {
            let explained = json!({
                "query":{"hybrid":{"queries":[{"match_all":{}}, vector]}},
                "explain":true,
            })
            .to_string();
            let source = oss_reader::dsl::parse_chunks([explained.as_bytes()]).expect("query");
            let Err(error) = service.query_shard("kn", 0, &source) else {
                panic!("hybrid knn explanations are unsupported");
            };
            assert_eq!(error.status, 501);
            assert!(
                error
                    .failure
                    .reason
                    .contains("[explain with a knn sub-query]")
            );
            assert_eq!(query_count(), queries_before);
            assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), before);
            assert_eq!(store.store().meter().bytes_read(), bytes);
            assert_eq!(effort.0.load(Ordering::Relaxed), effort_before);
        }
        let filtered = json!({
            "query":{"hybrid":{"queries":[top(), {"match_all":{}}], "filter":top()}},
        })
        .to_string();
        let source = oss_reader::dsl::parse_chunks([filtered.as_bytes()]).expect("query");
        let Err(error) = service.query_shard("kn", 0, &source) else {
            panic!("top-k is unsupported inside the ANN filter");
        };
        assert_eq!(error.status, 400);
        assert!(
            error.failure.reason.contains("the [knn] query here"),
            "{error:?}"
        );
        assert_eq!(effort.0.load(Ordering::Relaxed), effort_before);
        assert_eq!(query_count(), queries_before);
        assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), before);
        assert_eq!(store.store().meter().bytes_read(), bytes);
    }
    let mut wrong_dimension = radial();
    wrong_dimension["knn"]["v"]["vector"] = json!([1, 2]);
    wrong_dimension["knn"]["v"]
        .as_object_mut()
        .expect("query")
        .remove("method_parameters");
    let boundary_cases = [
        (wrong_dimension, "invalid dimension"),
        (
            json!({"knn":{"v":{"vector":[1,2],"k":1}}}),
            "invalid dimension",
        ),
        (
            json!({"knn":{"v":{"vector":[1,2,3],"k":1,"method_parameters":{"nprobes":2}}}}),
            "Unknown parameter 'nprobes'",
        ),
        (
            json!({"knn":{"v":{"vector":[1,2,3],"min_score":1.1}}}),
            "range [0, 1]",
        ),
        (
            json!({"knn":{"v":{"vector":[1,2,3],"max_distance":-1}}}),
            "non-negative",
        ),
    ];
    for (query, reason) in cases
        .into_iter()
        .map(|q| (q, "Unknown parameter 'ef_search'"))
        .chain(boundary_cases)
    {
        let reply = call(query.clone());
        assert_eq!(reply.status, 400, "{query}: {}", reply.text());
        assert!(reply.text().contains(reason), "{query}: {}", reply.text());
        assert_eq!(effort.0.load(Ordering::Relaxed), effort_before, "{query}");
        assert_eq!(
            S3Op::ALL.map(|op| store.store().meter().count(op)),
            before,
            "{query}: refusal warmed vectors"
        );
        assert_eq!(
            store.store().meter().bytes_read(),
            bytes,
            "{query}: refusal fetched bytes"
        );
        assert_eq!(
            query_count(),
            queries_before,
            "{query}: another vector clause ran before refusal"
        );
    }
    for query in [
        json!({"boosting":{"positive":top(),"negative":{"match_all":{}},"negative_boost":0.5}}),
        json!({"function_score":{"functions":[{"filter":top(),"weight":1}]}}),
        json!({"has_child":{"type":"child","query":top()}}),
    ] {
        let reply = call(query.clone());
        assert_eq!(reply.status, 400, "{query}: {}", reply.text());
        assert!(
            reply.text().contains("the [knn] query here"),
            "{query}: {}",
            reply.text()
        );
        assert_eq!(S3Op::ALL.map(|op| store.store().meter().count(op)), before);
        assert_eq!(query_count(), queries_before);
    }
    if !nested {
        let before = store.store().meter().count(S3Op::GetRange);
        let body = json!({"query":top(),"size":3}).to_string();
        let source = oss_reader::dsl::parse_chunks([body.as_bytes()]).expect("query");
        let result = service
            .query_shard("kn", 0, &source)
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(result.hits.hits.len(), 3);
        if lucene_store::page_cache::demand_paging_available() {
            assert!(
                store.store().meter().count(S3Op::GetRange) > before,
                "the query-only search must read still-cold vectors"
            );
        }
    }
    let mut valid = top();
    valid["knn"]["v"]["filter"] = json!({"knn":{"v":{"vector":[1,2,3],"min_score":0.01}}});
    let reply = call(valid);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let response: Value = serde_json::from_str(&reply.text()).expect("json");
    assert_eq!(
        response["hits"]["hits"].as_array().expect("hits").len(),
        if nested { 0 } else { 3 }
    );
    let ignored = json!({"knn":{"missing":{"vector":[1,2,3],"k":3,"ignore_unmapped":true,"filter":radial()}}});
    let reply = call(ignored);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let response: Value = serde_json::from_str(&reply.text()).expect("json");
    assert_eq!(response["hits"]["total"]["value"], 0);
    let inner_filter = json!({"knn":{"v":{"vector":[1,2,3],"min_score":0.1,"filter":radial()}}});
    for query in [
        json!({"nested":{"path":"missing","ignore_unmapped":true,"query":radial()}}),
        json!({"nested":{"path":"missing","ignore_unmapped":true,"query":inner_filter}}),
        json!({"has_child":{"type":"missing","ignore_unmapped":true,"query":radial()}}),
        json!({"has_parent":{"parent_type":"missing","ignore_unmapped":true,"query":radial()}}),
    ] {
        let reply = call(query.clone());
        assert_eq!(reply.status, 200, "{query}: {}", reply.text());
        let body: Value = serde_json::from_str(&reply.text()).expect("json");
        assert_eq!(body["hits"]["total"]["value"], 0, "{query}: {body}");
    }
}
