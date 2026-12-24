//! Power loss and failing disks: whatever step a disk fails at, and
//! whether the power loss tears the last write, the translog reopens with
//! every operation a sync acknowledged and nothing it was never given.
// ARITH: test sequence numbers, offsets and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_stock_engine::translog::{
    IndexOp, MemDisk, OpenMode, Operation, Translog, TranslogDisk, TranslogError, TranslogFile,
};

/// A [`MemDisk`] whose writes start failing after a budget of them.
#[derive(Clone)]
struct FaultDisk {
    inner: MemDisk,
    writes_left: Arc<AtomicUsize>,
}

impl FaultDisk {
    fn spend(&self) -> io::Result<()> {
        let left = self.writes_left.load(Ordering::SeqCst);
        if left == 0 {
            return Err(io::Error::other("injected disk failure"));
        }
        self.writes_left.store(left - 1, Ordering::SeqCst);
        Ok(())
    }
}

struct FaultFile {
    inner: Arc<dyn TranslogFile>,
    disk: FaultDisk,
}

impl TranslogFile for FaultFile {
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)
    }
    fn write_at(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.disk.spend()?;
        self.inner.write_at(offset, bytes)
    }
    fn sync(&self) -> io::Result<()> {
        self.disk.spend()?;
        self.inner.sync()
    }
}

impl TranslogDisk for FaultDisk {
    fn open(&self, name: &str, mode: OpenMode) -> io::Result<Arc<dyn TranslogFile>> {
        if mode != OpenMode::Read {
            self.spend()?;
        }
        Ok(Arc::new(FaultFile {
            inner: self.inner.open(name, mode)?,
            disk: self.clone(),
        }))
    }
    fn exists(&self, name: &str) -> io::Result<bool> {
        self.inner.exists(name)
    }
    fn remove(&self, name: &str) -> io::Result<bool> {
        self.spend()?;
        self.inner.remove(name)
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.spend()?;
        self.inner.rename(from, to)
    }
    fn sync_dir(&self) -> io::Result<()> {
        self.spend()?;
        self.inner.sync_dir()
    }
}

fn op(seq_no: i64, term: i64) -> Operation {
    Operation::Index(IndexOp {
        id: format!("d{seq_no}"),
        source: format!("{{\"seq\":{seq_no},\"term\":{term}}}").into_bytes(),
        routing: None,
        version: 1,
        auto_generated_id_timestamp: -1,
        seq_no,
        primary_term: term,
    })
}

/// The safe commit's local checkpoint the workload trims to: operations at
/// or below it are in Lucene, and the translog may drop them.
const SAFE_COMMIT: i64 = 10;

/// Runs a workload of adds, syncs, rolls, a term change and trims until the
/// disk fails. Returns the operations a sync acknowledged that are above the
/// safe commit once a trim started, and every one added, by sequence number.
fn workload(disk: Arc<dyn TranslogDisk>) -> (BTreeMap<i64, Operation>, BTreeMap<i64, Operation>) {
    let mut acked = BTreeMap::new();
    let mut added = BTreeMap::new();
    let mut pending = Vec::new();
    let Ok(mut t) = Translog::open(disk, "u", 1, 64) else {
        return (acked, added);
    };
    let mut term = 1;
    let run = (|| -> Result<(), TranslogError> {
        for seq in 0..40i64 {
            if seq == 25 {
                term = 2;
                t.set_primary_term(2)?;
                t.roll_generation()?;
            }
            let o = op(seq, term);
            added.insert(seq, o.clone());
            t.add(&o)?;
            pending.push(o);
            if seq % 4 == 3 {
                t.set_global_checkpoint(seq - 2);
                t.sync()?;
                for o in pending.drain(..) {
                    acked.insert(o.seq_no(), o);
                }
            }
            if seq == 27 {
                // The new primary drops the old term's operations above 22.
                // Once asked, they may or may not survive a failure.
                acked.retain(|s, _| *s <= 22 || *s >= 25);
                t.trim_operations(2, 22)?;
            }
            if seq % 9 == 8 {
                t.roll_generation()?;
                for o in pending.drain(..) {
                    acked.insert(o.seq_no(), o);
                }
            }
            if seq == 30 {
                acked.retain(|s, _| *s > SAFE_COMMIT);
                t.deletion_policy()
                    .set_local_checkpoint_of_safe_commit(SAFE_COMMIT)?;
                t.trim_unreferenced_readers()?;
            }
        }
        Ok(())
    })();
    if run.is_ok() {
        assert!(t.close().is_ok());
        acked.extend(pending.drain(..).map(|o| (o.seq_no(), o)));
    }
    (acked, added)
}

#[test]
fn after_any_failed_write_and_a_power_loss_every_acknowledged_operation_is_recovered() {
    let mut writes_without_failure = None;
    for budget in 0..400 {
        for torn in [false, true] {
            let mem = MemDisk::new();
            Translog::create_empty(&mem, "u", -1, 1, 1).unwrap();
            let disk = FaultDisk {
                inner: mem.clone(),
                writes_left: Arc::new(AtomicUsize::new(budget)),
            };
            let (acked, added) = workload(Arc::new(disk.clone()));
            if disk.writes_left.load(Ordering::SeqCst) > 0 {
                writes_without_failure.get_or_insert(budget);
            }
            mem.crash(torn);
            let mut t = Translog::open(Arc::new(mem.clone()), "u", 2, 64)
                .unwrap_or_else(|e| panic!("budget {budget} torn {torn}: reopen failed: {e}"));
            let mut snap = t.snapshot_all().unwrap();
            let mut found = BTreeMap::new();
            while let Some(o) = snap
                .next()
                .unwrap_or_else(|e| panic!("budget {budget} torn {torn}: {e}"))
            {
                found.insert(o.seq_no(), o);
            }
            for (seq, o) in &acked {
                assert_eq!(
                    found.get(seq),
                    Some(o),
                    "budget {budget} torn {torn}: acked seq# {seq} lost"
                );
            }
            for (seq, o) in &found {
                assert_eq!(
                    added.get(seq),
                    Some(o),
                    "budget {budget} torn {torn}: seq# {seq} never added"
                );
            }
        }
        if writes_without_failure.is_some() {
            break;
        }
    }
    assert!(
        writes_without_failure.is_some(),
        "the workload never finished: raise the budget"
    );
}

#[test]
fn a_failed_write_closes_the_translog() {
    let mem = MemDisk::new();
    Translog::create_empty(&mem, "u", -1, 1, 1).unwrap();
    let disk = FaultDisk {
        inner: mem.clone(),
        writes_left: Arc::new(AtomicUsize::new(1_000)),
    };
    let mut t = Translog::open(Arc::new(disk.clone()), "u", 1, 64).unwrap();
    t.add(&op(0, 1)).unwrap();
    disk.writes_left.store(0, Ordering::SeqCst);
    assert!(matches!(t.sync(), Err(TranslogError::Io(_))));
    disk.writes_left.store(1_000, Ordering::SeqCst);
    assert!(matches!(t.add(&op(1, 1)), Err(TranslogError::Closed)));
    assert!(matches!(t.sync(), Err(TranslogError::Closed)));
    assert!(matches!(t.roll_generation(), Err(TranslogError::Closed)));
    assert!(matches!(
        t.trim_operations(1, 0),
        Err(TranslogError::Closed)
    ));
    // As Java's: a closed translog deletes nothing and does not complain.
    assert!(t.trim_unreferenced_readers().is_ok());
}
