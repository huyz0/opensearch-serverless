//! Tests of the shard-kind seam: a search over a shard of another kind, whose
//! files are in memory and whose index metadata is a plain map, answers as
//! the same shard read from the bucket does.

use std::collections::BTreeMap;
use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_search::directory_reader::DirectoryReader;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use lucene_store::{ByteBuffersDirectory, DataOutput, Directory};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs, lucene_files, mapping};
use oss_types::settings::Source;

use crate::custom_analysis::Defined;
use crate::dsl::parse_chunks;
use crate::kind::{IndexInfo, SearchShard, ShardKind, apply_query_cache};
use crate::shared_mapping::SharedMapping;
use crate::{OpenShard, open_shard};

/// Index metadata kept in memory, as a shard of another kind holds it.
#[derive(Clone)]
struct Plain {
    uuid: String,
    mapping: Arc<SharedMapping>,
    analysis: Defined,
    settings: BTreeMap<String, String>,
}

impl IndexInfo for Plain {
    fn uuid(&self) -> &str {
        &self.uuid
    }

    fn mapping(&self) -> &Arc<SharedMapping> {
        &self.mapping
    }

    fn analysis(&self) -> &Defined {
        &self.analysis
    }

    fn settings(&self) -> &dyn Source {
        &self.settings
    }
}

/// A shard whose files are in memory.
struct Memory;

impl ShardKind for Memory {
    type Directory = ByteBuffersDirectory;
    type Meta = Plain;

    fn stages_disk_hnsw(_: &ByteBuffersDirectory) -> bool {
        false
    }
}

fn memory_shard(spec: &Spec, settings: &[(&str, &str)]) -> SearchShard<Memory> {
    let directory = ByteBuffersDirectory::new();
    for (name, bytes) in lucene_files(spec) {
        let mut out = directory.create_output(&name).expect("creates");
        out.write_bytes(&bytes);
        out.close().expect("closes");
    }
    // ALLOC: test only; the uuid, the mapping and the settings of one test index.
    let meta = Plain {
        uuid: format!("{}-uuid", spec.name),
        mapping: Arc::new(SharedMapping::from_json(&mapping(spec)).expect("mapping")),
        analysis: Defined::default(),
        settings: settings
            .iter()
            // ALLOC: test only; the few settings a test gives.
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    };
    let reader = DirectoryReader::open(&directory)
        .and_then(|r| r.soft_deletes_wrapper("__soft_deletes"))
        .expect("opens");
    apply_query_cache(&reader, &meta);
    SearchShard {
        directory: Arc::new(directory),
        reader,
        meta,
        shard: 0,
    }
}

fn bucket_shard(spec: &Spec) -> OpenShard<Emulator> {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    for (key, bytes) in blobs("", spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", &spec.name, 0).expect("opens")
}

// docs/specs/core-search-extraction AC-1
#[test]
fn a_search_over_another_kind_of_shard_answers_as_the_bucket_shard_does() {
    let spec = Spec::new("kinds", 40)
        .segments_of(15)
        .with_texts(1)
        .with_keywords(1);
    let memory = memory_shard(&spec, &[]);
    let bucket = bucket_shard(&spec);
    for body in [
        r#"{"query":{"match":{"x0":"w1 u1"}}}"#,
        r#"{"query":{"term":{"tag":"t1"}},"sort":[{"n":"desc"}],"size":5}"#,
        r#"{"query":{"range":{"n":{"gte":10}}},"aggs":{"k":{"terms":{"field":"k0"}},"m":{"max":{"field":"n"}}}}"#,
        r#"{"query":{"match_all":{}},"from":3,"size":4,"track_total_hits":true}"#,
    ] {
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        let analyzer = Analyzer::standard(None);
        let on_memory = crate::search::search(&memory, "kinds", &source, &analyzer);
        let on_bucket = crate::search::search(&bucket, "kinds", &source, &analyzer);
        let (on_memory, on_bucket) = (on_memory.expect(body), on_bucket.expect(body));
        assert!(on_bucket.total > 0, "{body}");
        assert_eq!(on_memory, on_bucket, "{body}");
    }
}

// docs/specs/core-search-extraction AC-2
#[test]
fn a_shard_of_another_kind_reads_its_settings_through_the_seam() {
    let spec = Spec::new("kinds-window", 10).with_texts(1);
    let window = |value: &str| {
        crate::result_window::max_result_window(
            &memory_shard(&spec, &[("index.max_result_window", value)]).meta,
        )
    };
    assert_eq!(window(" 5 "), 5);
    assert_eq!(window("none"), crate::search::MAX_RESULT_WINDOW);
    let shard = memory_shard(&spec, &[("index.max_result_window", "5")]);
    let body = r#"{"query":{"match_all":{}},"from":3,"size":4}"#;
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let refused = crate::search::search(&shard, "kinds-window", &source, &Analyzer::standard(None))
        .expect_err("past the window");
    assert_eq!(refused.status, 400);
    assert!(
        refused.failure.reason.contains("[5]"),
        "{}",
        refused.failure.reason
    );
}
