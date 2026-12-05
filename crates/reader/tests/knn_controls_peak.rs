//! Candidate scratch is reserved before searching. A separate process measures
//! the query so fixture construction cannot dominate its allocator peak.
//! Its own binary because the counting allocator is process-wide.

use std::sync::Arc;
#[path = "knn_controls_fixture/mod.rs"]
mod fixture;

use lucene_analysis::Analyzer;
use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{FsStore, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{hits_bytes, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};
use oss_testkit::{CountingAllocator, PeakWindow, TempDir, counting_allocator};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

const CHILD_ROOT: &str = "KNN_CONTROLS_PEAK_ROOT";
const TEST: &str = "the_candidate_limit_fits_the_bytes_reserved_before_search";

fn store(root: &std::path::Path) -> Arc<PooledStore<FsStore>> {
    let budget = MemoryBudget::new(
        &BudgetConfig::new(16 << 20)
            .with_pool(Pool::Transport, 16 << 20)
            .expect("fits"),
    );
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 16).expect("buffers");
    Arc::new(PooledStore::new(FsStore::new(root).expect("fs"), buffers))
}

fn measure(shard: &OpenShard<FsStore>, small: bool) {
    let dimension = if small { 8 } else { 32 };
    let k = if small { 1 } else { 10 };
    let ef = if small { 1 } else { 10000 };
    if small {
        use lucene_codecs::hnsw::HnswGraphView;
        let segment = &shard.reader.segment_readers()[0];
        let number = segment
            .field_infos()
            .fields
            .iter()
            .find(|f| f.name == "v")
            .unwrap()
            .number;
        let (_, reader) = segment.knn_vectors_for(number).unwrap().unwrap();
        let reader = reader.unwrap();
        let graph = reader
            .graph(number)
            .unwrap()
            .expect("forced tiny graph is present");
        assert_eq!(graph.max_conn(), 512);
        assert!(lucene_codecs::hnsw::expected_visited_nodes(1, graph.size()) < graph.size());
    }
    for (hybrid, filtered) in [(false, false), (true, false), (false, true), (true, true)] {
        if filtered && !small {
            continue;
        }
        let mut vector = serde_json::json!({"vector":vec![0.1;dimension],"k":k,"method_parameters":{"ef_search":ef}});
        if filtered {
            vector["filter"] = serde_json::json!({"range":{"n":{"lt":12}}});
        }
        let knn = serde_json::json!({"knn":{"v":vector}});
        let query = if hybrid {
            serde_json::json!({"hybrid":{"queries":[knn,{"term":{"tag":"does-not-match"}}]}})
        } else {
            knn
        };
        let body = serde_json::json!({"_source":false,"size":k,"query":query}).to_string();
        let source = parse_chunks([body.as_bytes()]).expect("query");
        let analyzer = Analyzer::standard(None);
        let warm = search(shard, "kn", &source, &analyzer).expect("warm");
        assert_eq!(warm.hits.len(), k);
        drop(warm);
        let bound = hits_bytes(&source, shard);
        let window = PeakWindow::start(&ALLOC);
        let previous_peak = ALLOC.max_allocated();
        // Cap has a process-lifetime high watermark, which can include a cold
        // open's temporary buffers. Enforce this query's actual live limit too.
        let limit = window.baseline().checked_add(bound).expect("fixture fits");
        ALLOC.set_limit(limit).expect("current heap fits");
        let searched = search(shard, "kn", &source, &analyzer);
        ALLOC.set_limit(usize::MAX).expect("release test cap");
        let result = searched.expect("search within reservation");
        assert_eq!(result.hits.len(), k);
        if ALLOC.max_allocated() > previous_peak {
            assert!(
                window.peak_bytes() <= bound,
                "query peak exceeds reservation"
            );
        }
        println!(
            "KNN_PEAK_VERIFIED small={small} filtered={filtered} hybrid={} ceiling={bound} live={}",
            result.parts.is_some(),
            window.live_bytes()
        );
    }
    if !small {
        use lucene_codecs::hnsw::HnswGraphView;
        // Check the fixture's persisted opt-in after the measured queries;
        // validation must not move their cold setup out of the measurement.
        for segment in shard.reader.segment_readers() {
            let number = segment
                .field_infos()
                .fields
                .iter()
                .find(|f| f.name == "v")
                .unwrap()
                .number;
            let (_, reader) = segment.knn_vectors_for(number).unwrap().unwrap();
            let reader = reader.unwrap();
            let graph = reader
                .graph(number)
                .unwrap()
                .expect("large graph is present");
            assert_eq!(
                graph.max_conn(),
                2,
                "fixture graph settings must reach the codec"
            );
        }
    }
}

#[test]
#[ignore = "slow"]
fn the_candidate_limit_fits_the_bytes_reserved_before_search() {
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("cache"));
        let shard =
            open_shard(store(std::path::Path::new(&root)), cache, "", "kn", 0).expect("open");
        measure(
            &shard,
            std::env::var_os("KNN_CONTROLS_SMALL_GRAPH").is_some(),
        );
        return;
    }
    for small in [false, true] {
        let dir = TempDir::new("knn-controls-peak");
        let store = store(dir.path());
        let mut spec = Spec::new("kn", if small { 32 } else { 30000 })
            .segments_of(if small { 32 } else { 15000 })
            .with_vectors(VectorSimilarityFunction::Euclidean)
            .with_vector_dimension(if small { 8 } else { 32 });
        if small {
            spec = spec.with_vector_graph(512, 32);
            spec.compound = false;
        } else {
            spec = spec.with_vector_graph(2, 4);
        }
        let mut files = blobs("", &spec);
        if small {
            fixture::force_graph(&mut files, &spec);
        }
        for (key, bytes) in files {
            store.put(&key, &mut SliceSource::new(&bytes)).unwrap();
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", TEST, "--ignored", "--nocapture"])
            .env(CHILD_ROOT, dir.path());
        if small {
            command.env("KNN_CONTROLS_SMALL_GRAPH", "1");
        }
        let output = command.output().expect("measure process");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{text}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            text.matches("KNN_PEAK_VERIFIED").count(),
            if small { 4 } else { 2 },
            "measurement did not execute: {text}"
        );
        assert!(
            text.contains("hybrid=false") && text.contains("hybrid=true"),
            "{text}"
        );
        print!("{text}");
    }
}
