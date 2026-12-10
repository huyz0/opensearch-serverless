//! docs/specs/ebs-cost-meter AC-4: the copies' disk work: each extent
//! copied is one write of its bytes, synced and published; each range a
//! search reads from disk one read of its bytes.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_blob::fs::DiskCount;
use oss_testkit::TempDir;

use super::{WAIT, body, open, read, s3, start};

// docs/specs/ebs-cost-meter AC-4
#[test]
fn copies_count_their_writes_and_syncs_and_reads_from_disk_their_bytes() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-disk-ops");
    let copies = start(&dir, &s3, 1 << 20, 100);
    let before = copies.disk_ops();
    assert_eq!(open(&copies), 2);
    assert!(copies.wait_idle(WAIT));
    assert_eq!(copies.stats().bytes, 12_000);
    let copied = copies.disk_ops().since(&before);
    assert_eq!(
        copied,
        DiskCount {
            writes: 2,
            write_bytes: 12_000,
            write_ios: 2,
            syncs: 2,
            dir_syncs: 2,
            ..DiskCount::default()
        }
    );
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    let before = copies.disk_ops();
    assert_eq!(
        read(&*store, "pack/p", 2_500, 500),
        body(30_000, 2)[2_500..3_000]
    );
    // A range outside the held extents goes to S3, not the disk.
    assert_eq!(
        read(&*store, "pack/p", 5_000, 10),
        body(30_000, 2)[5_000..5_010]
    );
    let served = copies.disk_ops().since(&before);
    assert_eq!(
        served,
        DiskCount {
            reads: 1,
            read_bytes: 500,
            read_ios: 1,
            ..DiskCount::default()
        }
    );
}
