//! docs/specs/shard-copy AC-7: a 64 MiB copy moves through the caller's
//! 1 MiB buffer and the copier allocates nothing in proportion to the
//! blob. Its own binary, because the counting allocator is process-wide.

use std::sync::Arc;

use oss_blob::copy::{Blob, NoPace, local_key};
use oss_blob::{BlobResult, BlobStore, ChunkSource, Emulator, FsStore, RelayCopier, ShardCopier};
use oss_testkit::{CountingAllocator, PeakWindow, TempDir, counting_allocator};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

const OBJECT: u64 = 64 << 20;
const BUF: usize = 1 << 20;
/// Heap beyond the start point: paths, a staged name, the GET's state.
const BOUND: usize = 256 << 10;

/// A body produced on the fly, so the test holds none of it.
struct Pattern {
    len: u64,
    sent: u64,
}

impl ChunkSource for Pattern {
    fn len(&self) -> u64 {
        self.len
    }

    fn fill(&mut self, buf: &mut [u8]) -> BlobResult<usize> {
        let left = usize::try_from(self.len.saturating_sub(self.sent)).unwrap_or(usize::MAX);
        let n = left.min(buf.len());
        for (i, b) in buf.iter_mut().take(n).enumerate() {
            *b = (self.sent.wrapping_add(i as u64) % 251) as u8;
        }
        self.sent = self.sent.saturating_add(n as u64);
        Ok(n)
    }

    fn rewind(&mut self) -> BlobResult<()> {
        self.sent = 0;
        Ok(())
    }
}

#[test]
fn a_64_mib_copy_streams_through_the_callers_buffer() {
    let source = Arc::new(Emulator::new(OBJECT.saturating_mul(2), 3));
    let mut buf = vec![0u8; BUF];
    source
        .put(
            "seg/big",
            &mut Pattern {
                len: OBJECT,
                sent: 0,
            },
            &mut buf,
        )
        .expect("seed");
    let dir = TempDir::new("copy-peak");
    let local = FsStore::new(dir.path()).expect("open");
    let copier = RelayCopier::new(source, Arc::new(NoPace));
    let wanted = [Blob::new("seg/big", OBJECT)];

    let window = PeakWindow::start(&ALLOC);
    let report = copier.copy(&wanted, &local, &mut buf).expect("copy");
    let peak = window
        .check_below(BOUND)
        .expect("the copy allocated in proportion to the blob");

    assert_eq!((report.copied, report.bytes), (1, OBJECT));
    assert_eq!(
        local
            .head(&local_key("seg/big", 0, OBJECT))
            .expect("head")
            .map(|m| m.len),
        Some(OBJECT)
    );
    eprintln!("peak above start: {peak} bytes");
}
