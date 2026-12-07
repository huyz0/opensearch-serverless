//! Storage and memory admission checks for widened k-NN queries.

use super::*;
use oss_testkit::PeakWindow;

pub(super) fn compare_effort_storage_and_reservations() {
    use oss_reader::dsl::parse_chunks;
    use std::cell::Cell;

    let _warm = WarmAdvice(vector_warm::at_open());
    vector_warm::set_at_open(false);
    let store = support::store();
    let spec = Spec::new("kn", 1024)
        .segments_of(512)
        .with_vectors(VectorSimilarityFunction::Euclidean)
        .with_vector_dimension(32);
    for (key, bytes) in oss_testkit::index::blobs("", &spec) {
        store
            .put(&key, &mut SliceSource::new(&bytes))
            .expect("fixture");
    }
    let bytes_and_ops = || {
        let meter = store.store().meter();
        (
            S3Op::ALL.map(|op| meter.count(op)),
            meter.bytes_read(),
            meter.bytes_written(),
        )
    };
    let delta = |before: ([u64; S3Op::ALL.len()], u64, u64)| {
        let (ops, read, written) = bytes_and_ops();
        (
            S3Op::ALL.map(|op| ops[op.index()].checked_sub(before.0[op.index()]).unwrap()),
            read.checked_sub(before.1).unwrap(),
            written.checked_sub(before.2).unwrap(),
        )
    };
    let make_service = || {
        let cache = Arc::new(
            PageCache::new(PageCacheConfig {
                page_size: 4096,
                download_window: Some(4096),
                ..PageCacheConfig::default()
            })
            .expect("page cache"),
        );
        let open = MemoryBudget::new(
            &BudgetConfig::new(64 << 20)
                .with_pool(Pool::OpenIndexes, 64 << 20)
                .expect("pool"),
        );
        SearchService::new(Arc::clone(&store), cache, "", support::NODE, &open)
    };
    let query = |effort: Option<usize>| {
        let mut knn = json!({"vector": vec![0.5; 32], "k": 3});
        if let Some(effort) = effort {
            knn["method_parameters"] = json!({"ef_search": effort});
        }
        let body = json!({"query":{"knn":{"v":knn}},"size":10}).to_string();
        parse_chunks([body.as_bytes()]).expect("effort query")
    };
    let measure = |effort| {
        let service = make_service();
        let source = query(Some(effort));
        let reserved = Cell::new(0);
        let before = bytes_and_ops();
        let result = service
            .query_shard_reserving("kn", 0, &source, &|bytes| {
                reserved.set(bytes);
                Ok(())
            })
            .unwrap_or_else(|error| panic!("{error:?}"));
        let cold = delta(before);
        assert_eq!(result.hits.total, 3);
        assert!(cold.0[S3Op::Get.index()] > 0);
        assert!(cold.1 > 0);
        assert_eq!(cold.0[S3Op::Put.index()], 0);
        assert_eq!(cold.0[S3Op::List.index()], 0);
        assert_eq!(cold.2, 0);
        let before = bytes_and_ops();
        let window = Cell::new(None);
        let result = service
            .query_shard_reserving("kn", 0, &source, &|bytes| {
                assert_eq!(bytes, reserved.get());
                window.set(Some(PeakWindow::start(&ALLOCATOR)));
                Ok(())
            })
            .unwrap_or_else(|error| panic!("{error:?}"));
        let peak = window.into_inner().expect("admitted").peak_bytes();
        assert_eq!(result.hits.total, 3);
        let warm = delta(before);
        assert_eq!(warm, ([0; S3Op::ALL.len()], 0, 0));
        let before = bytes_and_ops();
        let refused = service.query_shard_reserving("kn", 0, &source, &|bytes| {
            let short = reserved.get().checked_sub(1).expect("positive reservation");
            assert!(bytes > short);
            Err(std::io::Error::other("request memory pool exhausted"))
        });
        let Err(error) = refused else {
            panic!("one byte short must fail before the query runs");
        };
        assert_eq!(error.status, 429);
        assert_eq!(delta(before), ([0; S3Op::ALL.len()], 0, 0));
        eprintln!(
            "effort={effort} cold={cold:?} warm={warm:?} warm_peak={peak} reserved={}",
            reserved.get()
        );
        (cold, reserved.get(), peak)
    };
    let (plain, baseline, baseline_peak) = measure(3);
    let (wider, reserved, wider_peak) = measure(128);
    assert_eq!(wider, plain);
    assert!(reserved > baseline);
    assert!(
        wider_peak.saturating_sub(baseline_peak) <= reserved.saturating_sub(baseline),
        "wider peak {wider_peak} vs {baseline_peak} exceeded reservation {reserved} vs {baseline}"
    );

    let service = make_service();
    let live = Arc::new(ObservedEffort(AtomicUsize::new(0), Some(128)));
    assert!(service.set_knn_effort_source(live.clone()));
    let observed = |effort, expected_bytes| {
        service
            .query_shard_reserving("kn", 0, &query(effort), &|bytes| {
                assert_eq!(bytes, expected_bytes);
                Ok(())
            })
            .unwrap_or_else(|error| panic!("{error:?}"))
            .hits
            .hits
    };
    let explicit_wider = observed(Some(128), reserved);
    assert_eq!(live.0.load(Ordering::Relaxed), 0);
    let before = bytes_and_ops();
    let implicit_wider = observed(None, reserved);
    assert_eq!(implicit_wider, explicit_wider);
    assert_eq!(delta(before), ([0; S3Op::ALL.len()], 0, 0));
    assert_eq!(live.0.load(Ordering::Relaxed), 1);
    assert_eq!(observed(Some(3), baseline).len(), 3);
    assert_eq!(live.0.load(Ordering::Relaxed), 1);

    let explicit = query(Some(100));
    let width_bytes = Cell::new(0);
    let explicit = service
        .query_shard_reserving("kn", 0, &explicit, &|bytes| {
            width_bytes.set(bytes);
            Ok(())
        })
        .expect("explicit first pass")
        .hits
        .hits;

    let body = json!({"query":{"knn":{"v":{
        "vector": vec![0.5; 32], "k": 3, "rescore": true,
        "method_parameters": {"ef_search": 3}
    }}},"size":10})
    .to_string();
    let source = parse_chunks([body.as_bytes()]).expect("rescore query");
    let wrong_dimension = parse_chunks([br#"{"query":{"knn":{"v":{
        "vector":[0.5],"k":3,"rescore":true,"method_parameters":{"ef_search":3}
    }}},"size":10}"#
        .as_slice()])
    .expect("dimension is validated against the mapping");
    let before = bytes_and_ops();
    let Err(error) = service.query_shard_reserving("kn", 0, &wrong_dimension, &|bytes| {
        if bytes >= width_bytes.get() {
            return Err(std::io::Error::other("request memory pool exhausted"));
        }
        Ok(())
    }) else {
        panic!("the query vector must match the mapped dimension");
    };
    assert_eq!(error.status, 400);
    assert!(format!("{error:?}").contains("Query vector has invalid dimension"));
    assert_eq!(delta(before), ([0; S3Op::ALL.len()], 0, 0));
    let before = bytes_and_ops();
    let refused = service.query_shard_reserving("kn", 0, &source, &|bytes| {
        assert_eq!(bytes, width_bytes.get());
        assert!(bytes > baseline);
        Err(std::io::Error::other("request memory pool exhausted"))
    });
    assert_eq!(refused.err().expect("rescore admission").status, 429);
    let rescored = service
        .query_shard_reserving("kn", 0, &source, &|bytes| {
            assert_eq!(bytes, width_bytes.get());
            Ok(())
        })
        .expect("rescore first pass")
        .hits
        .hits;
    assert_eq!(rescored, explicit);
    assert_eq!(rescored.len(), 3);
    assert_eq!(delta(before), ([0; S3Op::ALL.len()], 0, 0));

    let body = json!({
        "size": 1,
        "explain": true,
        "query": {"hybrid": {"queries": [
            {"knn":{"v":{"vector":vec![0.5; 32],"k":3,"method_parameters":{"ef_search":1024}}}},
            {"match_all":{}}
        ]}}
    })
    .to_string();
    let mut explained = parse_chunks([body.as_bytes()]).expect("hybrid query");
    explained.fusion = Some(Default::default());
    let before = bytes_and_ops();
    let stats = oss_reader::knn::stats::snapshot();
    let Err(error) = service.query_shard_reserving("kn", 0, &explained, &|bytes| {
        if bytes >= reserved {
            return Err(std::io::Error::other("request memory pool exhausted"));
        }
        Ok(())
    }) else {
        panic!("hybrid vector explain should be refused");
    };
    assert_eq!(error.status, 501, "{error:?}");
    assert!(error.failure.reason.contains("knn sub-query"));
    assert_eq!(delta(before), ([0; S3Op::ALL.len()], 0, 0));
    assert_eq!(oss_reader::knn::stats::snapshot(), stats);

    #[cfg(target_os = "linux")]
    if let Some(pager) = lucene_store::paged_input::Pager::global().filter(|p| p.supports(4096)) {
        let _restore = PagerBudget(pager, pager.budget());
        pager.set_budget(96 << 10);
        let service = make_service();
        let lexical = parse_chunks([br#"{"size":0}"#.as_slice()]).expect("lexical query");
        service
            .query_shard("kn", 0, &lexical)
            .unwrap_or_else(|error| panic!("{error:?}"));
        let before = bytes_and_ops();
        let queries = oss_reader::knn::stats::snapshot();
        let Err(error) = service.query_shard_reserving("kn", 0, &query(Some(128)), &|_| Ok(()))
        else {
            panic!("widened search must not traverse nonresident vector pages");
        };
        assert_eq!(error.status, 429);
        assert!(
            error
                .failure
                .cause
                .as_ref()
                .is_some_and(|cause| cause.reason.contains("pager hold"))
        );
        assert_eq!(delta(before), ([0; S3Op::ALL.len()], 0, 0));
        assert_eq!(oss_reader::knn::stats::snapshot(), queries);
        let Err(error) = service.query_shard_reserving("kn", 0, &source, &|_| Ok(())) else {
            panic!("rescore must hold the resident vector pages before traversal");
        };
        assert_eq!(error.status, 429);
        assert!(
            error
                .failure
                .cause
                .as_ref()
                .is_some_and(|cause| cause.reason.contains("pager hold"))
        );
        assert_eq!(delta(before), ([0; S3Op::ALL.len()], 0, 0));
        assert_eq!(oss_reader::knn::stats::snapshot(), queries);
    }
    scroll_counts_only_after_reserving_effort(store);
}

#[cfg(target_os = "linux")]
struct PagerBudget(&'static lucene_store::paged_input::Pager, u64);

#[cfg(target_os = "linux")]
impl Drop for PagerBudget {
    fn drop(&mut self) {
        self.0.set_budget(self.1);
    }
}

struct FixedScroll(oss_format::PointInTime);

impl oss_node::search::ScrollViews for FixedScroll {
    fn capture(
        &self,
        _: &mut oss_rest::Request<'_>,
        _: &str,
        _: u64,
        _: Option<&[u32]>,
    ) -> Result<oss_format::PointInTime, oss_rest::RestError> {
        Ok(self.0.clone())
    }

    fn release(
        &self,
        _: &mut oss_rest::Request<'_>,
        _: &[String],
    ) -> Result<usize, oss_rest::RestError> {
        Ok(1)
    }
}

fn scroll_counts_only_after_reserving_effort(
    store: Arc<oss_blob::PooledStore<oss_blob::Emulator>>,
) {
    use oss_format::{CommitManifest, PitFile, PitShard, PointInTime, Register, ShardRef};

    let key = ShardRef {
        index: "kn",
        uuid: "kn-uuid",
        shard: 0,
    }
    .manifest_key("")
    .expect("key");
    let mut bytes = Vec::new();
    store
        .get(&key, oss_blob::ByteRange::Full, &mut |chunk: &[u8]| {
            bytes.extend_from_slice(chunk);
            Ok(())
        })
        .expect("manifest");
    let commit =
        CommitManifest::parse(Register::parse(&bytes).expect("register").value).expect("commit");
    let view = PointInTime {
        id: "AAAAAAAAAAAAAAAAAAAAAA".to_owned(),
        index: "kn".to_owned(),
        index_uuid: Some("kn-uuid".to_owned()),
        expires_at_millis: u64::MAX,
        capturing: false,
        shards: vec![PitShard {
            shard: 0,
            term: commit.term,
            files: commit
                .files()
                .iter()
                .map(|file| PitFile {
                    name: file.name.to_string(),
                    location: file.location.encode(),
                    length: file.length,
                })
                .collect(),
        }],
    };
    let budget = MemoryBudget::new(&support::budget_config());
    let node = support::start_with(store, &budget);
    assert!(node.service.set_scroll_views(Arc::new(FixedScroll(view))));
    let pressure = budget
        .try_reserve(
            Pool::RequestBodies,
            budget
                .available(Pool::RequestBodies)
                .checked_sub(128 << 10)
                .unwrap(),
        )
        .expect("reserve all but 128 KiB");
    let body = json!({"query":{"knn":{"v":{
        "vector": vec![0.5; 32], "k": 3, "method_parameters": {"ef_search": 1024}
    }}},"size":0})
    .to_string();
    let scroll = || {
        support::request(
            node.addr(),
            "POST",
            "/kn/_search?scroll=1m",
            Some(body.as_bytes()),
        )
    };
    let before = oss_reader::knn::stats::snapshot();
    let source = oss_reader::dsl::parse_chunks([body.as_bytes()]).expect("query");
    let Err(error) = node.service.query_shard("kn", 0, &source) else {
        panic!("internal queries must reserve their wider graph search");
    };
    assert_eq!(error.status, 429);
    assert_eq!(oss_reader::knn::stats::snapshot(), before);

    let refused = scroll();
    assert_eq!(refused.status, 429, "{}", refused.text());
    assert!(refused.text().contains("circuit_breaking_exception"));
    assert_eq!(oss_reader::knn::stats::snapshot(), before);
    drop(pressure);
    let accepted = scroll();
    assert_eq!(accepted.status, 200, "{}", accepted.text());
    assert!(oss_reader::knn::stats::snapshot().queries > before.queries);
}
