//! docs/specs/local-copy-wiring: a shard opened by the search service is
//! copied, and a later cold open of it reads its files from disk.

use std::sync::Arc;
use std::time::Duration;

use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::copy::NoPace;
use oss_blob::{BlobStore, Emulator, PooledStore, S3Op, Shared, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::ShardFiles;
use oss_testkit::TempDir;
use oss_testkit::index::{Spec, blobs};

use super::SearchService;
use crate::local_copy::{LocalCopies, Settings};

fn s3() -> Arc<Emulator> {
    let s3 = Arc::new(Emulator::new(64 << 20, 1));
    for (key, bytes) in blobs("", &Spec::new("idx", 200)) {
        s3.put(&key, &mut SliceSource::new(&bytes), &mut [0u8; 4096])
            .expect("put");
    }
    s3
}

fn budget() -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::OpenIndexes, 32 << 20)
            .and_then(|c| c.with_pool(Pool::Transport, 4 << 20))
            .expect("fits"),
    )
}

/// A cold service, with its own page cache, over `reader`.
fn service(reader: Arc<dyn BlobStore>, budget: &MemoryBudget) -> SearchService<Shared> {
    let buffers = BufferPool::new(budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("cache"));
    SearchService::new(
        Arc::new(PooledStore::new(Shared::new(reader), buffers)),
        cache,
        "",
        "node-1",
        budget,
    )
}

// docs/specs/local-copy-wiring AC-3, AC-6, AC-7
#[test]
fn an_opened_shard_is_copied_and_a_cold_reopen_reads_no_file_bytes_from_s3() {
    let s3 = s3();
    let dir = TempDir::new("search-local-copy");
    let budget = budget();
    let copies = LocalCopies::start_paced(
        &Settings {
            dir: dir.path().to_path_buf(),
            bytes: 64 << 20,
            max_extents: 10_000,
            bytes_per_second: 1 << 30,
            confirm: None,
            confirm_bulk: None,
        },
        Arc::clone(&s3) as Arc<dyn BlobStore>,
        Arc::new(NoPace),
        &budget,
    )
    .expect("starts");
    let reader = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);

    let first = service(Arc::clone(&reader), &budget);
    assert!(first.set_local_copies(Arc::clone(&copies)));
    assert!(!first.set_local_copies(Arc::clone(&copies)), "once only");
    first.open("idx", 0).expect("opens");
    assert!(copies.wait_idle(Duration::from_secs(10)));
    let stats = copies.stats();
    assert!(stats.copied > 0 && stats.failed == 0, "{stats:?}");

    // A second node over the same disk, cold: its open reads the commit's
    // registers from S3 and no file byte.
    let second = service(Arc::clone(&reader), &budget);
    assert!(second.set_local_copies(Arc::clone(&copies)));
    let before = s3.meter().count(S3Op::GetRange);
    second.open("idx", 0).expect("opens");
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        before,
        "no ranged GET of S3"
    );
    assert!(copies.wait_idle(Duration::from_secs(10)));
    assert_eq!(copies.stats().queued, 1, "the reopen queues nothing");

    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 1).expect("fits");
    let pooled = PooledStore::new(Shared::new(Arc::clone(&s3) as Arc<dyn BlobStore>), buffers);
    let (files, meta) = ShardFiles::open_with_meta(&pooled, "", "idx", 0).expect("locate");
    assert_eq!(second.open_prefetch(&files, &meta).0.gap_bytes, 0);
    let plain = service(Arc::clone(&s3) as Arc<dyn BlobStore>, &budget);
    assert!(plain.local_copies().is_none());
    assert_eq!(
        plain.open_prefetch(&files, &meta).0.gap_bytes,
        oss_reader::prefetch::OpenPrefetch::default().gap_bytes
    );
}

// docs/specs/ebs-accept AC-7
#[test]
fn an_open_notes_a_shard_on_node_disks_with_its_commits_writer_and_never_one_in_the_bucket() {
    let s3 = s3();
    let spec = Spec::new("disks", 20).with_settings(r#"{"index.serverless.storage.mode":"ebs"}"#);
    for (key, mut bytes) in blobs("", &spec) {
        if key.ends_with("/manifest") {
            // The holders its gate confirmed (ADR 0907).
            let plain: &[u8] = b"\"stage_seq\":1}";
            let at = bytes
                .windows(plain.len())
                .position(|w| w == plain)
                .expect("end");
            bytes.truncate(at);
            bytes.extend_from_slice(b"\"stage_seq\":1,\"holders\":[\"h1\",\"h2\"]}");
        }
        s3.put(&key, &mut SliceSource::new(&bytes), &mut [0u8; 4096])
            .expect("put");
    }
    let dir = TempDir::new("search-local-copy-disks");
    let budget = budget();
    let copies = LocalCopies::start_paced(
        &Settings {
            dir: dir.path().to_path_buf(),
            bytes: 64 << 20,
            max_extents: 10_000,
            bytes_per_second: 1 << 30,
            confirm: None,
            confirm_bulk: None,
        },
        Arc::clone(&s3) as Arc<dyn BlobStore>,
        Arc::new(NoPace),
        &budget,
    )
    .expect("starts");
    let service = service(Arc::clone(&s3) as Arc<dyn BlobStore>, &budget);
    assert!(service.set_local_copies(Arc::clone(&copies)));
    service.open("disks", 0).expect("opens");
    service.open("idx", 0).expect("opens");
    let noted = copies.on_disks("disks/0").expect("on node disks");
    assert_eq!(&*noted.uuid, "disks-uuid");
    assert_eq!(
        noted.writer.as_deref(),
        Some("testkit"),
        "the manifest's writer"
    );
    let holders: Vec<&str> = noted.holders.iter().map(|h| &**h).collect();
    assert_eq!(holders, ["h1", "h2"], "the manifest's holders");
    assert_eq!(copies.on_disks("idx/0"), None, "in the bucket");
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_node_keeping_no_local_copies_refuses_a_shard_on_node_disks_retryably() {
    let s3 = s3();
    let spec = Spec::new("disks", 20).with_settings(r#"{"index.serverless.storage.mode":"ebs"}"#);
    for (key, bytes) in blobs("", &spec) {
        s3.put(&key, &mut SliceSource::new(&bytes), &mut [0u8; 4096])
            .expect("put");
    }
    let budget = budget();
    let plain = service(Arc::clone(&s3) as Arc<dyn BlobStore>, &budget);
    let before = s3.meter().count(S3Op::GetRange);
    let refused = plain.open("disks", 0).expect_err("refused");
    assert_eq!(refused.status, 503);
    assert_eq!(
        refused.failure.kind,
        oss_reader::failure::NO_SHARD_AVAILABLE
    );
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        before,
        "no segment byte read"
    );
    plain.open("idx", 0).expect("a hybrid index opens");
}

// docs/specs/ebs-accept AC-7
#[test]
fn an_open_no_holder_answered_fails_retryably_as_no_shard_available() {
    let answer = super::super::open_shard::open_failure(
        "disks",
        oss_reader::ReaderError::Blob(oss_blob::BlobError::NoHolder),
    );
    let super::super::Answer::Search(e) = answer else {
        panic!("a search failure");
    };
    assert_eq!(e.status, 503);
    assert_eq!(e.failure.kind, oss_reader::failure::NO_SHARD_AVAILABLE);
}
