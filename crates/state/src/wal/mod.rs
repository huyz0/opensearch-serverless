//! The write-ahead log of one replica ([ADR 0903]): hard state, entries
//! and truncations as CRC-framed records in segment files, written ahead
//! of a [`Persist`] answer and synced in groups.
//!
//! [ADR 0903]: ../../../../docs/adr/0903-the-state-role-persists-a-wal-and-snapshots.md

mod codec;
mod recover;

use std::io;
use std::sync::Arc;

pub use codec::{MAX_FRAME, Record, decode, encode};
pub use recover::Recovered;

use crate::disk::{Disk, DiskFile};
use crate::raft::{HardState, Persist};

/// Why a log could not be opened or written.
#[derive(Debug)]
pub enum WalError {
    /// The disk failed. After a failed sync the replica must stop: a retry
    /// proves nothing about what reached the disk.
    Io(io::Error),
    /// A frame before the log's end is bad, or the records do not follow
    /// one another: the replica refuses to start rather than serve it.
    Corrupt(&'static str),
}

impl From<io::Error> for WalError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Bytes a segment grows to before the next record starts a new one.
pub const SEGMENT_BYTES: u64 = 64 << 20;

fn segment_name(first: u64) -> String {
    format!("wal-{first:020}")
}

/// A deliberately planted fault in the log, so a simulation can show it
/// catches each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum WalBug {
    /// The real behaviour.
    #[default]
    None,
    /// A sync reports success without syncing.
    SkipSync,
    /// A new segment's creation is not made durable before it is used.
    NoDirSyncOnRoll,
    /// A truncation is never written.
    DropTruncate,
}

/// The open log: appends to its newest segment.
pub struct Wal {
    disk: Arc<dyn Disk>,
    file: Arc<dyn DiskFile>,
    len: u64,
    segment: u64,
    last: u64,
    sealed: Vec<(String, u64)>,
    hard: HardState,
    segment_limit: u64,
    dirty: bool,
    failed: bool,
    #[cfg(any(test, feature = "sim"))]
    bug: WalBug,
}

impl Wal {
    /// Opens (or creates) the log in `disk` and returns what it holds.
    ///
    /// # Errors
    /// The disk failed, or the log is corrupt before its end.
    pub fn open(disk: Arc<dyn Disk>) -> Result<(Self, Recovered), WalError> {
        Self::open_with(disk, SEGMENT_BYTES)
    }

    /// As [`Wal::open`], rolling segments at `segment_limit` bytes.
    ///
    /// # Errors
    /// The disk failed, or the log is corrupt before its end.
    pub fn open_with(
        disk: Arc<dyn Disk>,
        segment_limit: u64,
    ) -> Result<(Self, Recovered), WalError> {
        let recovered = recover::recover(disk.as_ref())?;
        let (file, len, segment) = match recovered.last_segment.clone() {
            Some((name, len, segment)) => (disk.open(&name, false)?, len, segment),
            None => {
                let file = disk.open(&segment_name(1), true)?;
                disk.sync_dir()?;
                (file, 0, 1)
            }
        };
        let wal = Self {
            disk,
            file,
            len,
            segment,
            last: recovered
                .base
                .saturating_add(u64::try_from(recovered.log.len()).unwrap_or(u64::MAX)),
            sealed: recovered.sealed.clone(),
            hard: recovered.hard,
            segment_limit,
            dirty: false,
            failed: false,
            #[cfg(any(test, feature = "sim"))]
            bug: WalBug::None,
        };
        let mut wal = wal;
        if !recovered.anchored {
            // A crash lost the start of the newest segment: begin a new
            // one so older segments can be deleted later.
            let last = recovered
                .base
                .saturating_add(u64::try_from(recovered.log.len()).unwrap_or(u64::MAX));
            wal.roll(last)?;
            wal.sync_inner()?;
        }
        Ok((wal, recovered))
    }

    /// Plants a fault.
    #[cfg(any(test, feature = "sim"))]
    pub fn plant(&mut self, bug: WalBug) {
        self.bug = bug;
    }

    #[cfg(any(test, feature = "sim"))]
    fn bug(&self, bug: WalBug) -> bool {
        self.bug == bug
    }

    #[cfg(not(any(test, feature = "sim")))]
    fn bug(&self, _bug: WalBug) -> bool {
        false
    }

    /// Writes `persist` (hard state, then truncation, then entries)
    /// without syncing; [`Wal::sync`] makes it durable.
    ///
    /// # Errors
    /// The disk failed.
    pub fn write(&mut self, persist: &Persist) -> Result<(), WalError> {
        self.check()?;
        let done = self.write_inner(persist);
        self.latch(done)
    }

    // A failure is final: no later call touches the disk, so a retried
    // fsync can never report success for pages the first one lost.
    fn check(&self) -> Result<(), WalError> {
        if self.failed {
            return Err(WalError::Io(io::Error::other("the log failed earlier")));
        }
        Ok(())
    }

    fn latch(&mut self, done: Result<(), WalError>) -> Result<(), WalError> {
        if done.is_err() {
            self.failed = true;
        }
        done
    }

    fn write_inner(&mut self, persist: &Persist) -> Result<(), WalError> {
        let before = self.last;
        let mut buf = Vec::new();
        if let Some(h) = persist.hard {
            self.hard = h;
            encode(&Record::Hard(h), &mut buf);
        }
        if let Some(from) = persist
            .truncate_from
            .filter(|_| !self.bug(WalBug::DropTruncate))
        {
            encode(&Record::Truncate(from), &mut buf);
        }
        if let Some(at) = persist.rebase {
            encode(&Record::Rebase(at), &mut buf);
            self.last = at;
        }
        if let Some(from) = persist.truncate_from {
            self.last = self.last.min(from.saturating_sub(1));
        }
        for e in &persist.append {
            encode(&Record::Entry(e.clone()), &mut buf);
            self.last = e.index;
        }
        if buf.is_empty() {
            return Ok(());
        }
        if self.len >= self.segment_limit {
            self.roll(before)?;
        }
        self.file.append(&buf)?;
        self.len = self
            .len
            .saturating_add(u64::try_from(buf.len()).unwrap_or(0));
        self.dirty = true;
        Ok(())
    }

    /// Deletes the oldest segments whose entries all lie at or before
    /// `index`, which a durable snapshot now covers. The newest segment is
    /// never deleted.
    ///
    /// # Errors
    /// The disk failed.
    pub fn compact_to(&mut self, index: u64) -> Result<(), WalError> {
        self.check()?;
        let done = self.compact_inner(index);
        self.latch(done)
    }

    fn compact_inner(&mut self, index: u64) -> Result<(), WalError> {
        // The newest segment holds the hard state the older ones also hold.
        self.sync_inner()?;
        let mut gone = 0usize;
        for (name, end) in &self.sealed {
            if *end > index {
                break;
            }
            self.disk.remove(name)?;
            gone = gone.saturating_add(1);
        }
        if gone > 0 {
            self.sealed.drain(..gone);
            self.disk.sync_dir()?;
        }
        Ok(())
    }

    /// Makes everything written durable: one fsync for however many
    /// writes came since the last.
    ///
    /// # Errors
    /// The disk failed; the replica must stop.
    pub fn sync(&mut self) -> Result<(), WalError> {
        self.check()?;
        let done = self.sync_inner();
        self.latch(done)
    }

    fn sync_inner(&mut self) -> Result<(), WalError> {
        if self.dirty && self.bug(WalBug::SkipSync) {
            self.dirty = false;
        }
        if self.dirty {
            self.file.sync()?;
            self.dirty = false;
        }
        Ok(())
    }

    // The old segment is synced and the new one's creation made durable
    // before anything is written to it; it opens with the hard state so no
    // later cut of the log's front can lose the vote.
    fn roll(&mut self, last: u64) -> Result<(), WalError> {
        self.file.sync()?;
        let old = segment_name(self.segment);
        self.sealed.push((old, last));
        self.segment = self.segment.saturating_add(1);
        let file = self.disk.open(&segment_name(self.segment), true)?;
        if !self.bug(WalBug::NoDirSyncOnRoll) {
            self.disk.sync_dir()?;
        }
        let mut buf = Vec::new();
        encode(&Record::Hard(self.hard), &mut buf);
        encode(&Record::Start(last), &mut buf);
        file.append(&buf)?;
        self.len = u64::try_from(buf.len()).unwrap_or(0);
        self.file = file;
        self.dirty = true;
        Ok(())
    }
}
