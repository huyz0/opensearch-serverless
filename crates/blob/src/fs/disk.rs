//! What an [`FsStore`](super::FsStore) asks of its disk for objects
//! ([spec](../../../../docs/specs/ebs-cost-meter/SPEC.md)): on EBS a
//! node's local copies are billed by IOPS and throughput, which the
//! request meter cannot show (a PUT here is a file write and two syncs).
//!
//! Counted: each object written and each range read, once, with its bytes
//! and as EBS I/Os (bytes over [`EBS_IO_BYTES`], rounded up, at least
//! one: one file's writes or one range's reads are sequential, so a volume
//! merges them), each object file sync and the directory sync that
//! publishes it. A write counts its declared length before its body, a
//! failed one too; a read counts once its range is known, so a missing
//! object counts nothing. Not counted:
//! registers and locks (state operations, counted by
//! [`MeteredState`](crate::state::MeteredState)), and the syncs of
//! directories a put creates (once a directory). Reads count page cache
//! hits too, an upper bound on what the volume served.

use std::sync::atomic::{AtomicU64, Ordering};

/// The largest I/O EBS counts as one operation on an SSD volume (gp3,
/// io2): 256 KiB.
pub const EBS_IO_BYTES: u64 = 256 << 10;

/// The live counts.
#[derive(Debug, Default)]
pub struct DiskCounts {
    writes: AtomicU64,
    write_bytes: AtomicU64,
    write_ios: AtomicU64,
    reads: AtomicU64,
    read_bytes: AtomicU64,
    read_ios: AtomicU64,
    syncs: AtomicU64,
    dir_syncs: AtomicU64,
}

/// A copy of the counts at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiskCount {
    /// Objects written (staged files, a failed one too).
    pub writes: u64,
    /// Bytes written.
    pub write_bytes: u64,
    /// Writes as EBS I/Os.
    pub write_ios: u64,
    /// Ranges read.
    pub reads: u64,
    /// Bytes read.
    pub read_bytes: u64,
    /// Reads as EBS I/Os.
    pub read_ios: u64,
    /// Object file syncs.
    pub syncs: u64,
    /// Directory syncs publishing an object.
    pub dir_syncs: u64,
}

impl DiskCount {
    /// IOPS by the optimistic rule: writes and reads as EBS I/Os, a sync
    /// none. Not a lower bound: it assumes no merging of small writes.
    #[must_use]
    pub fn optimistic_ops(&self) -> u64 {
        self.write_ios.saturating_add(self.read_ios)
    }

    /// IOPS by the pessimistic rule: the optimistic count plus one for each
    /// sync of a file or directory.
    #[must_use]
    pub fn pessimistic_ops(&self) -> u64 {
        self.optimistic_ops()
            .saturating_add(self.syncs)
            .saturating_add(self.dir_syncs)
    }

    /// The counts since `earlier`.
    #[must_use]
    pub fn since(&self, earlier: &Self) -> Self {
        Self {
            writes: self.writes.saturating_sub(earlier.writes),
            write_bytes: self.write_bytes.saturating_sub(earlier.write_bytes),
            write_ios: self.write_ios.saturating_sub(earlier.write_ios),
            reads: self.reads.saturating_sub(earlier.reads),
            read_bytes: self.read_bytes.saturating_sub(earlier.read_bytes),
            read_ios: self.read_ios.saturating_sub(earlier.read_ios),
            syncs: self.syncs.saturating_sub(earlier.syncs),
            dir_syncs: self.dir_syncs.saturating_sub(earlier.dir_syncs),
        }
    }
}

impl DiskCounts {
    /// The counts now.
    #[must_use]
    pub fn get(&self) -> DiskCount {
        let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
        DiskCount {
            writes: load(&self.writes),
            write_bytes: load(&self.write_bytes),
            write_ios: load(&self.write_ios),
            reads: load(&self.reads),
            read_bytes: load(&self.read_bytes),
            read_ios: load(&self.read_ios),
            syncs: load(&self.syncs),
            dir_syncs: load(&self.dir_syncs),
        }
    }

    pub(super) fn wrote(&self, len: u64) {
        io(&self.writes, &self.write_bytes, &self.write_ios, len);
    }

    pub(super) fn read(&self, len: u64) {
        io(&self.reads, &self.read_bytes, &self.read_ios, len);
    }

    pub(super) fn synced(&self) {
        self.syncs.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn synced_dir(&self) {
        self.dir_syncs.fetch_add(1, Ordering::Relaxed);
    }
}

/// One call of `len` bytes into its count, byte count and I/O count.
fn io(ops: &AtomicU64, bytes: &AtomicU64, ios: &AtomicU64, len: u64) {
    ops.fetch_add(1, Ordering::Relaxed);
    bytes.fetch_add(len, Ordering::Relaxed);
    ios.fetch_add(len.div_ceil(EBS_IO_BYTES).max(1), Ordering::Relaxed);
}
