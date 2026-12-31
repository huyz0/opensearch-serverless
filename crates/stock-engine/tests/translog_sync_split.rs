//! A sync taken holding the translog and run without it: syncs run out of
//! order, wait behind another's fsync, fail, or meet a roll, and every
//! operation a finished sync reported survives a power loss.
// ARITH: test sequence numbers and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use oss_stock_engine::translog::{
    IndexOp, MemDisk, OpenMode, Operation, Translog, TranslogDisk, TranslogError, TranslogFile,
};

#[path = "fault_disk/mod.rs"]
mod fault_disk;
use fault_disk::FaultDisk;

fn op(seq_no: i64) -> Operation {
    Operation::Index(IndexOp {
        id: format!("d{seq_no}"),
        source: format!("{{\"seq\":{seq_no}}}").into_bytes(),
        routing: None,
        version: 1,
        auto_generated_id_timestamp: -1,
        seq_no,
        primary_term: 1,
    })
}

/// Every sequence number the translog on `mem` holds after a power loss.
fn after_power_loss(mem: &MemDisk) -> Vec<i64> {
    mem.crash(false);
    let mut t = Translog::open(Arc::new(mem.clone()), "u", 1, 64).unwrap();
    let mut snapshot = t.snapshot_all().unwrap();
    let mut seq_nos = Vec::new();
    while let Some(o) = snapshot.next().unwrap() {
        seq_nos.push(o.seq_no());
    }
    seq_nos.sort_unstable();
    seq_nos
}

/// (holding, released, held) of [`SlowDisk`]'s fsync hold.
type Hold = (bool, bool, bool);

/// A [`MemDisk`] that counts fsyncs of generation files and can hold the
/// first one until released.
#[derive(Clone)]
struct SlowDisk {
    inner: MemDisk,
    fsyncs: Arc<AtomicUsize>,
    /// (holding, released): while `holding`, the next generation fsync waits
    /// until `released`.
    gate: Arc<(Mutex<Hold>, Condvar)>,
}

impl SlowDisk {
    fn new(inner: MemDisk) -> Self {
        Self {
            inner,
            fsyncs: Arc::default(),
            gate: Arc::default(),
        }
    }

    /// Holds the next generation fsync.
    fn hold(&self) {
        *self.gate.0.lock().unwrap() = (true, false, false);
    }

    /// Waits until an fsync is held.
    fn wait_held(&self) {
        let (lock, cv) = &*self.gate;
        let _held = cv.wait_while(lock.lock().unwrap(), |s| !s.2).unwrap();
    }

    fn release(&self) {
        let (lock, cv) = &*self.gate;
        lock.lock().unwrap().1 = true;
        cv.notify_all();
    }
}

struct SlowFile {
    inner: Arc<dyn TranslogFile>,
    generation: bool,
    disk: SlowDisk,
}

impl TranslogFile for SlowFile {
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)
    }
    fn write_at(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.inner.write_at(offset, bytes)
    }
    fn sync(&self) -> io::Result<()> {
        if self.generation {
            self.disk.fsyncs.fetch_add(1, Ordering::SeqCst);
            let (lock, cv) = &*self.disk.gate;
            let mut s = lock.lock().unwrap();
            if s.0 {
                s.0 = false;
                s.2 = true;
                cv.notify_all();
                let _released = cv.wait_while(s, |s| !s.1).unwrap();
            }
        }
        self.inner.sync()
    }
}

impl TranslogDisk for SlowDisk {
    fn open(&self, name: &str, mode: OpenMode) -> io::Result<Arc<dyn TranslogFile>> {
        Ok(Arc::new(SlowFile {
            inner: self.inner.open(name, mode)?,
            generation: name.ends_with(".tlog"),
            disk: self.clone(),
        }))
    }
    fn exists(&self, name: &str) -> io::Result<bool> {
        self.inner.exists(name)
    }
    fn list(&self) -> io::Result<Vec<String>> {
        // LIST: a local test disk, no object store.
        self.inner.list()
    }
    fn remove(&self, name: &str) -> io::Result<bool> {
        self.inner.remove(name)
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.inner.rename(from, to)
    }
    fn sync_dir(&self) -> io::Result<()> {
        self.inner.sync_dir()
    }
}

fn open_slow() -> (MemDisk, SlowDisk, Translog) {
    let mem = MemDisk::new();
    Translog::create_empty(&mem, "u", -1, 1, 1).unwrap();
    let disk = SlowDisk::new(mem.clone());
    let t = Translog::open(Arc::new(disk.clone()), "u", 1, 64).unwrap();
    (mem, disk, t)
}

#[test]
fn a_later_sync_run_first_covers_an_earlier_one() {
    let (mem, disk, mut t) = open_slow();
    t.add(&op(0)).unwrap();
    let first = t.take_sync().unwrap();
    t.add(&op(1)).unwrap();
    let second = t.take_sync().unwrap();
    let before = disk.fsyncs.load(Ordering::SeqCst);
    assert_eq!(second.run().unwrap(), [1]);
    assert_eq!(first.run().unwrap(), [0], "the earlier one reports its own");
    assert_eq!(
        disk.fsyncs.load(Ordering::SeqCst) - before,
        1,
        "the later fsync covered the earlier sync"
    );
    drop(t);
    assert_eq!(after_power_loss(&mem), [0, 1]);
}

#[test]
fn nothing_taken_is_durable_before_it_runs() {
    let (mem, _disk, mut t) = open_slow();
    t.add(&op(0)).unwrap();
    t.sync().unwrap();
    t.add(&op(1)).unwrap();
    let taken = t.take_sync().unwrap();
    drop(taken);
    drop(t);
    assert_eq!(after_power_loss(&mem), [0]);
}

#[test]
fn syncs_waiting_behind_one_fsync_share_the_next() {
    let (mem, disk, t) = open_slow();
    let t = Arc::new(Mutex::new(t));
    t.lock().unwrap().add(&op(0)).unwrap();
    let first = t.lock().unwrap().take_sync().unwrap();
    disk.hold();
    let before = disk.fsyncs.load(Ordering::SeqCst);
    thread::scope(|scope| {
        let held = scope.spawn(move || first.run().unwrap());
        disk.wait_held();
        // The translog is free while that fsync runs: three more writers
        // add and take syncs, then wait behind it.
        let waiting: Vec<_> = (1..4)
            .map(|seq| {
                let taken = {
                    let mut t = t.lock().unwrap();
                    t.add(&op(seq)).unwrap();
                    t.take_sync().unwrap()
                };
                scope.spawn(move || taken.run().unwrap())
            })
            .collect();
        disk.release();
        assert_eq!(held.join().unwrap(), [0]);
        let mut reported: Vec<i64> = waiting
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect();
        reported.sort_unstable();
        assert_eq!(reported, [1, 2, 3]);
    });
    assert_eq!(
        disk.fsyncs.load(Ordering::SeqCst) - before,
        2,
        "one fsync for the held sync, one for the three behind it"
    );
    drop(t);
    assert_eq!(after_power_loss(&mem), [0, 1, 2, 3]);
}

#[test]
fn a_roll_waits_for_a_running_sync_and_covers_a_taken_one() {
    let (mem, disk, t) = open_slow();
    let t = Arc::new(Mutex::new(t));
    t.lock().unwrap().add(&op(0)).unwrap();
    let running = t.lock().unwrap().take_sync().unwrap();
    disk.hold();
    thread::scope(|scope| {
        let held = scope.spawn(move || running.run().unwrap());
        disk.wait_held();
        let taken = {
            let mut t = t.lock().unwrap();
            t.add(&op(1)).unwrap();
            t.take_sync().unwrap()
        };
        let (holds, held_t) = mpsc::sync_channel(1);
        let roll = {
            let t = Arc::clone(&t);
            scope.spawn(move || {
                let mut t = t.lock().unwrap();
                holds.send(()).unwrap();
                t.roll_generation().unwrap();
            })
        };
        held_t.recv().unwrap();
        thread::sleep(Duration::from_millis(50));
        assert!(!roll.is_finished(), "the roll waits for the running fsync");
        disk.release();
        assert_eq!(held.join().unwrap(), [0]);
        roll.join().unwrap();
        // Taken before the roll and run after it, with nothing synced since:
        // the roll made it durable, and its checkpoint must not overwrite
        // the new generation's.
        assert_eq!(taken.run().unwrap(), [1]);
    });
    let t = Arc::into_inner(t).unwrap().into_inner().unwrap();
    assert_eq!(t.current_generation(), 3);
    drop(t);
    mem.crash(false);
    let again = Translog::open(Arc::new(mem.clone()), "u", 1, 64).unwrap();
    assert_eq!(
        again.current_generation(),
        4,
        "translog.ckp names the rolled generation"
    );
    drop(again);
    assert_eq!(after_power_loss(&mem), [0, 1]);
}

#[test]
fn a_failed_fsync_without_the_translog_closes_it() {
    let mem = MemDisk::new();
    Translog::create_empty(&mem, "u", -1, 1, 1).unwrap();
    let disk = FaultDisk {
        inner: mem.clone(),
        writes_left: Arc::new(AtomicUsize::new(1_000)),
    };
    let mut t = Translog::open(Arc::new(disk.clone()), "u", 1, 64).unwrap();
    t.add(&op(0)).unwrap();
    t.sync().unwrap();
    t.add(&op(1)).unwrap();
    let first = t.take_sync().unwrap();
    t.add(&op(2)).unwrap();
    let second = t.take_sync().unwrap();
    disk.writes_left.store(0, Ordering::SeqCst);
    assert!(matches!(second.run(), Err(TranslogError::Io(_))));
    disk.writes_left.store(1_000, Ordering::SeqCst);
    assert!(
        matches!(first.run(), Err(TranslogError::Closed)),
        "a sync behind a failed one reports nothing durable"
    );
    assert!(matches!(t.add(&op(3)), Err(TranslogError::Closed)));
    assert!(matches!(t.take_sync(), Err(TranslogError::Closed)));
    assert!(matches!(t.sync(), Err(TranslogError::Closed)));
    drop(t);
    assert_eq!(after_power_loss(&mem)[..1], [0]);
}

#[test]
fn a_sync_with_nothing_new_reports_what_earlier_syncs_made_durable() {
    let (_mem, disk, mut t) = open_slow();
    t.add(&op(0)).unwrap();
    // A roll syncs on its own; a taken sync then has nothing to fsync, and
    // the translog keeps what the roll made durable for its holder.
    t.roll_generation().unwrap();
    let before = disk.fsyncs.load(Ordering::SeqCst);
    let taken = t.take_sync().unwrap();
    assert_eq!(taken.run().unwrap(), Vec::<i64>::new());
    drop(t.take_sync().unwrap());
    assert_eq!(t.take_persisted(), [0], "a dropped sync loses none");
    assert_eq!(disk.fsyncs.load(Ordering::SeqCst), before);
}

#[test]
fn a_sync_run_after_its_translog_is_gone_writes_nothing() {
    let (mem, _disk, mut t) = open_slow();
    t.add(&op(0)).unwrap();
    let stale = t.take_sync().unwrap();
    drop(t);
    // The copy reopens on the same files and moves on.
    let mut again = Translog::open(Arc::new(mem.clone()), "u", 1, 64).unwrap();
    again.add(&op(1)).unwrap();
    assert_eq!(again.sync().unwrap(), [1]);
    assert!(matches!(stale.run(), Err(TranslogError::Closed)));
    drop(again);
    assert_eq!(
        after_power_loss(&mem),
        [1],
        "the reopened checkpoint stands"
    );
}

#[test]
fn a_sync_taken_before_the_translog_failed_fails_too() {
    let mem = MemDisk::new();
    Translog::create_empty(&mem, "u", -1, 1, 1).unwrap();
    let disk = FaultDisk {
        inner: mem.clone(),
        writes_left: Arc::new(AtomicUsize::new(1_000)),
    };
    let mut t = Translog::open(Arc::new(disk.clone()), "u", 1, 64).unwrap();
    t.add(&op(0)).unwrap();
    let taken = t.take_sync().unwrap();
    // The roll's own sync succeeds (generation fsync, checkpoint write and
    // fsync), then the roll fails halfway, closing the translog.
    disk.writes_left.store(3, Ordering::SeqCst);
    assert!(t.roll_generation().is_err());
    disk.writes_left.store(1_000, Ordering::SeqCst);
    assert!(
        matches!(taken.run(), Err(TranslogError::Closed)),
        "Java's ensureSynced throws once the translog closed on a tragic event"
    );
    assert!(
        t.trim_unreferenced_readers().is_ok(),
        "a closed translog trims nothing"
    );
}
