//! A [`Disk`] that counts the operations a journal makes on it
//! ([spec](../../../docs/specs/ebs-cost-meter/SPEC.md)): EBS bills
//! provisioned IOPS and throughput, so a replica's disk work is a cost.
//!
//! Every call is counted before it is passed on, a failed one too (the
//! volume did the work or part of it). Counters are atomics shared with
//! whoever reads them; no call waits on another. Reads count every
//! `read_at`, page cache hits too, so they are an upper bound on what the
//! volume served. Truncate, remove and the directory listing are not
//! counted: their metadata reaches the volume at the next sync, which the
//! pessimistic rule charges.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::disk::{Disk, DiskFile};

/// The largest I/O EBS counts as one operation on an SSD volume (gp3,
/// io2): 256 KiB. A write or read counts its bytes over this, rounded up,
/// I/O by I/O.
pub const EBS_IO_BYTES: u64 = 256 << 10;

/// The live counts of one disk.
#[derive(Debug, Default)]
pub struct DiskCounts {
    appends: AtomicU64,
    append_bytes: AtomicU64,
    reads: AtomicU64,
    read_bytes: AtomicU64,
    syncs: AtomicU64,
    dir_syncs: AtomicU64,
    write_ios: AtomicU64,
    read_ios: AtomicU64,
}

/// A copy of a disk's counts at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiskCount {
    /// Appends to journal files.
    pub appends: u64,
    /// Bytes appended.
    pub append_bytes: u64,
    /// Reads from journal files.
    pub reads: u64,
    /// Bytes read.
    pub read_bytes: u64,
    /// File syncs.
    pub syncs: u64,
    /// Directory syncs.
    pub dir_syncs: u64,
    /// Appends as EBS I/Os: each one's bytes over [`EBS_IO_BYTES`],
    /// rounded up, at least one.
    pub write_ios: u64,
    /// Reads as EBS I/Os, by the same rule (page cache hits included).
    pub read_ios: u64,
}

impl DiskCount {
    /// IOPS by the optimistic rule: appends and reads as EBS I/Os, a sync
    /// costing none (the volume merges it with the writes it flushes). Not
    /// a lower bound: it assumes no merging of back-to-back small writes
    /// into one I/O, which a volume may do.
    #[must_use]
    pub fn optimistic_ops(&self) -> u64 {
        self.write_ios.saturating_add(self.read_ios)
    }

    /// IOPS by the pessimistic rule: the optimistic count plus one for each
    /// file or directory sync.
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
            appends: self.appends.saturating_sub(earlier.appends),
            append_bytes: self.append_bytes.saturating_sub(earlier.append_bytes),
            reads: self.reads.saturating_sub(earlier.reads),
            read_bytes: self.read_bytes.saturating_sub(earlier.read_bytes),
            syncs: self.syncs.saturating_sub(earlier.syncs),
            dir_syncs: self.dir_syncs.saturating_sub(earlier.dir_syncs),
            write_ios: self.write_ios.saturating_sub(earlier.write_ios),
            read_ios: self.read_ios.saturating_sub(earlier.read_ios),
        }
    }
}

impl DiskCounts {
    /// The counts now.
    #[must_use]
    pub fn get(&self) -> DiskCount {
        let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
        DiskCount {
            appends: load(&self.appends),
            append_bytes: load(&self.append_bytes),
            reads: load(&self.reads),
            read_bytes: load(&self.read_bytes),
            syncs: load(&self.syncs),
            dir_syncs: load(&self.dir_syncs),
            write_ios: load(&self.write_ios),
            read_ios: load(&self.read_ios),
        }
    }

    /// One call of `len` bytes into its count, byte count and I/O count.
    fn io(ops: &AtomicU64, bytes: &AtomicU64, ios: &AtomicU64, len: usize) {
        let len = u64::try_from(len).unwrap_or(u64::MAX);
        ops.fetch_add(1, Ordering::Relaxed);
        bytes.fetch_add(len, Ordering::Relaxed);
        ios.fetch_add(len.div_ceil(EBS_IO_BYTES).max(1), Ordering::Relaxed);
    }
}

/// A disk whose operations are counted into a shared [`DiskCounts`].
pub struct CountingDisk {
    inner: Box<dyn Disk>,
    counts: Arc<DiskCounts>,
}

impl CountingDisk {
    /// `inner`, counted into `counts`.
    #[must_use]
    pub fn new(inner: Box<dyn Disk>, counts: Arc<DiskCounts>) -> Self {
        Self { inner, counts }
    }
}

struct CountingFile {
    inner: Arc<dyn DiskFile>,
    counts: Arc<DiskCounts>,
}

impl Disk for CountingDisk {
    fn names(&self) -> io::Result<Vec<String>> {
        self.inner.names()
    }

    fn open(&self, name: &str, create: bool) -> io::Result<Arc<dyn DiskFile>> {
        // ALLOC: one handle a journal file opened, a few a replica.
        Ok(Arc::new(CountingFile {
            inner: self.inner.open(name, create)?,
            counts: Arc::clone(&self.counts),
        }))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        self.inner.remove(name)
    }

    fn sync_dir(&self) -> io::Result<()> {
        self.counts.dir_syncs.fetch_add(1, Ordering::Relaxed);
        self.inner.sync_dir()
    }

    fn lock(&self) -> io::Result<Option<Box<dyn Send + Sync>>> {
        self.inner.lock()
    }
}

impl DiskFile for CountingFile {
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }

    fn append(&self, bytes: &[u8]) -> io::Result<()> {
        let c = &self.counts;
        DiskCounts::io(&c.appends, &c.append_bytes, &c.write_ios, bytes.len());
        self.inner.append(bytes)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let c = &self.counts;
        DiskCounts::io(&c.reads, &c.read_bytes, &c.read_ios, buf.len());
        self.inner.read_at(offset, buf)
    }

    fn sync(&self) -> io::Result<()> {
        self.counts.syncs.fetch_add(1, Ordering::Relaxed);
        self.inner.sync()
    }

    fn truncate(&self, len: u64) -> io::Result<()> {
        self.inner.truncate(len)
    }
}

#[cfg(test)]
#[path = "counting_tests.rs"]
mod tests;
