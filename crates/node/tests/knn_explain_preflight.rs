//! Vector `_explain` refusals precede vector execution through GET and POST.
//! Own process: query counters and warm advice are process-global.

#![cfg(feature = "reader")]

mod support;

use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, S3Op, SliceSource};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::search::{SearchService, routes};
use oss_reader::{knn::stats, vector_warm};
use oss_rest::{Router, Server};
use oss_testkit::index::{Spec, doc_id};
use serde_json::{Value, json};
use std::{net::TcpListener, sync::Arc};

struct WarmAdvice(bool);
impl Drop for WarmAdvice {
    fn drop(&mut self) {
        vector_warm::set_at_open(self.0);
    }
}

#[test]
fn get_and_post_explain_refuse_before_any_ann_execution() {
    for warm_at_open in [true, false] {
        for method in ["GET", "POST"] {
            fixture(warm_at_open, method);
        }
    }
}

fn fixture(warm_at_open: bool, cold_method: &str) {
    let _warm = WarmAdvice(vector_warm::at_open());
    vector_warm::set_at_open(warm_at_open);
    let store = support::store();
    let spec = Spec::new("kn", 512)
        .segments_of(256)
        .with_vectors(VectorSimilarityFunction::Euclidean);
    for (key, bytes) in oss_testkit::index::blobs("", &spec) {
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
    let router = routes(Router::new(), service).expect("routes");
    let budget = MemoryBudget::new(&support::budget_config());
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("listener"),
        support::server_config(),
        router,
        &budget,
    )
    .expect("server");
    let path = format!("/kn/_explain/{}", doc_id(0));
    let call = |method: &str, query: Value| {
        let body = json!({"query":query}).to_string();
        support::request(server.local_addr(), method, &path, Some(body.as_bytes()))
    };
    let cold_before = S3Op::ALL.map(|op| store.store().meter().count(op));
    let cold_bytes = store.store().meter().bytes_read();
    let cold_queries = stats::snapshot();
    let cold = call(
        cold_method,
        json!({"knn":{"v":{"vector":[1,2,3],"k":1,
        "method_parameters":{"ef_search":10000},"rescore":true}}}),
    );
    assert_eq!(cold.status, 400, "{}", cold.text());
    assert_eq!(stats::snapshot(), cold_queries);
    assert_eq!(
        S3Op::ALL.map(|op| store.store().meter().count(op)),
        cold_before,
        "cold {cold_method} unsupported explain opened storage with warm_at_open={warm_at_open}"
    );
    assert_eq!(store.store().meter().bytes_read(), cold_bytes);
    let percolate = json!({"percolate":{"field":"q","document":{"tag":"t0"}}});
    for query in [
        percolate.clone(),
        json!({"bool":{"should":[
        {"knn":{"v":{"vector":[1,2,3],"k":1}}},percolate]}}),
    ] {
        let reply = call(cold_method, query);
        assert_eq!(reply.status, 400, "{}", reply.text());
        let error: Value = serde_json::from_str(&reply.text()).expect("json");
        assert_eq!(
            error["error"]["reason"],
            "explain of a percolate query is not supported by this node yet"
        );
        assert_eq!(stats::snapshot(), cold_queries);
        assert_eq!(
            S3Op::ALL.map(|op| store.store().meter().count(op)),
            cold_before
        );
        assert_eq!(store.store().meter().bytes_read(), cold_bytes);
    }
    let lexical = call("POST", json!({"match_all":{}}));
    assert_eq!(lexical.status, 200, "{}", lexical.text());
    assert_eq!(
        serde_json::from_str::<Value>(&lexical.text()).expect("json")["matched"],
        true
    );
    let top = json!({"knn":{"v":{"vector":[1,2,3],"k":1,
        "method_parameters":{"ef_search":10000},"rescore":true}}});
    let mut disabled_rescore = top.clone();
    disabled_rescore["knn"]["v"]["rescore"] = json!(false);
    let cases = [
        top.clone(),
        disabled_rescore,
        json!({"bool":{"should":[top],"_name":"named"}}),
        json!({"constant_score":{"filter":top}}),
        json!({"dis_max":{"queries":[top]}}),
        json!({"function_score":{"query":top,"weight":1}}),
        json!({"nested":{"path":"c","query":top}}),
        json!({"knn":{"v":{"vector":[1,2,3],"min_score":0.1}}}),
        json!({"script_score":{"query":{"match_all":{}},"script":{"source":"knn_score","lang":"knn",
            "params":{"field":"v","query_value":[1,2,3],"space_type":"l2"}}}}),
    ];
    let script = call(
        "POST",
        json!({"script_score":{"query":{"match_all":{}},
        "script":{"source":"_score * 2","lang":"expression"}}}),
    );
    assert_eq!(script.status, 400, "{}", script.text());
    assert!(
        script.text().contains("range or other points query"),
        "{}",
        script.text()
    );
    let absent = call("GET", json!({"term":{"tag":"absent"}}));
    assert_eq!(absent.status, 200, "{}", absent.text());
    assert_eq!(
        serde_json::from_str::<Value>(&absent.text()).expect("json")["matched"],
        false
    );
    let before = S3Op::ALL.map(|op| store.store().meter().count(op));
    let bytes = store.store().meter().bytes_read();
    let queries = stats::snapshot();
    for method in ["GET", "POST"] {
        for query in &cases {
            let reply = call(method, query.clone());
            assert_eq!(reply.status, 400, "{method} {query}: {}", reply.text());
            assert!(
                reply
                    .text()
                    .contains("explain of a knn query is not supported"),
                "{method} {query}: {}",
                reply.text()
            );
            assert_eq!(
                stats::snapshot(),
                queries,
                "{method} {query}: executed vectors"
            );
            assert_eq!(
                S3Op::ALL.map(|op| store.store().meter().count(op)),
                before,
                "{method} {query}: vector fetches"
            );
            assert_eq!(
                store.store().meter().bytes_read(),
                bytes,
                "{method} {query}: vector bytes"
            );
        }
    }
    let lexical = call("GET", json!({"match_all":{}}));
    assert_eq!(lexical.status, 200, "{}", lexical.text());
    assert_eq!(
        serde_json::from_str::<Value>(&lexical.text()).expect("json")["matched"],
        true
    );
}
