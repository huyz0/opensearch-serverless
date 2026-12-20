//! A replica's disk that stamps the time of every operation it finishes
//! ([ADR 0909] P8): a driver inside a batch, sync or export is stuck only
//! when its disk has finished nothing for a while, so a long snapshot that
//! keeps writing is not, and a hung fsync is.
//!
//! [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use oss_state::disk::{Disk, DiskFile};

/// When a disk last finished an operation.
#[derive(Debug)]
pub struct DiskClock {
    epoch: Instant,
    // Milliseconds from `epoch` to the last finished operation.
    last: AtomicU64,
}

impl Default for DiskClock {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
            last: AtomicU64::new(0),
        }
    }
}

impl DiskClock {
    fn stamp(&self) {
        let ms = u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last.fetch_max(ms, Ordering::Relaxed);
    }

    /// How long ago the disk last finished an operation (since the clock
    /// started, when none has).
    #[must_use]
    pub fn idle(&self) -> Duration {
        let last = Duration::from_millis(self.last.load(Ordering::Relaxed));
        self.epoch.elapsed().saturating_sub(last)
    }
}

/// `disk`, stamping `clock` after every operation it finishes, failed or
/// not (a failure is an answer).
#[must_use]
pub fn watched(disk: Arc<dyn Disk>) -> (Arc<dyn Disk>, Arc<DiskClock>) {
    let clock = Arc::new(DiskClock::default());
    let out = Stamped {
        disk,
        clock: Arc::clone(&clock),
    };
    (Arc::new(out), clock)
}

struct Stamped {
    disk: Arc<dyn Disk>,
    clock: Arc<DiskClock>,
}

struct StampedFile {
    file: Arc<dyn DiskFile>,
    clock: Arc<DiskClock>,
}

// Runs `f` and stamps `clock` when it returns.
fn timed<T>(clock: &DiskClock, f: impl FnOnce() -> T) -> T {
    let out = f();
    clock.stamp();
    out
}

impl Disk for Stamped {
    fn names(&self) -> io::Result<Vec<String>> {
        timed(&self.clock, || self.disk.names())
    }

    fn open(&self, name: &str, create: bool) -> io::Result<Arc<dyn DiskFile>> {
        let file = timed(&self.clock, || self.disk.open(name, create))?;
        Ok(Arc::new(StampedFile {
            file,
            clock: Arc::clone(&self.clock),
        }))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        timed(&self.clock, || self.disk.remove(name))
    }

    fn sync_dir(&self) -> io::Result<()> {
        timed(&self.clock, || self.disk.sync_dir())
    }
}

impl DiskFile for StampedFile {
    fn len(&self) -> io::Result<u64> {
        timed(&self.clock, || self.file.len())
    }

    fn append(&self, bytes: &[u8]) -> io::Result<()> {
        timed(&self.clock, || self.file.append(bytes))
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        timed(&self.clock, || self.file.read_at(offset, buf))
    }

    fn sync(&self) -> io::Result<()> {
        timed(&self.clock, || self.file.sync())
    }

    fn truncate(&self, len: u64) -> io::Result<()> {
        timed(&self.clock, || self.file.truncate(len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_finished_operation_moves_the_clock() {
        let dir = std::env::temp_dir().join(format!("oss-stamped-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let disk: Arc<dyn Disk> = oss_state::fsdisk::FsDisk::open(&dir).expect("disk");
        let (disk, clock) = watched(disk);
        std::thread::sleep(Duration::from_millis(200));
        assert!(clock.idle() >= Duration::from_millis(200));
        let f = disk.open("a", true).expect("open");
        assert!(clock.idle() < Duration::from_millis(200));
        std::thread::sleep(Duration::from_millis(200));
        f.append(b"x").expect("append");
        f.sync().expect("sync");
        let mut b = [0_u8; 1];
        f.read_at(0, &mut b).expect("read");
        assert_eq!(f.len().expect("len"), 1);
        f.truncate(0).expect("truncate");
        disk.sync_dir().expect("sync dir");
        assert!(disk.names().expect("names").contains(&"a".to_owned()));
        disk.remove("a").expect("remove");
        assert!(clock.idle() < Duration::from_millis(200));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
