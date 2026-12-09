//! The replica a node serves: requests decided under one lock, records
//! staged, and one leader writing and fsyncing each group. Every answer,
//! a refusal or one that wrote nothing included, waits until everything
//! staged before its decision is synced, so nothing answered rests on a
//! record a crash can still drop.

use std::ops::Range;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use crate::codec::{self, Record};
use crate::decide::{self, Put, PutReq, ReadEnd, ReadRange};
use crate::disk::Disk;
use crate::error::{OpenError, Refusal};
use crate::journal::{Journal, MAX_JOURNAL_BYTES, MAX_STAGED, SEGMENT_BYTES};
use crate::replay;
use crate::state::{Loc, State};

mod forget;
mod group;
mod read;
mod run;
mod stats;

pub use forget::HeldEpochs;
pub use run::{MAX_RUN_BYTES, MAX_RUN_ENTRIES, Run, RunAnswer};
pub use stats::Stats;

/// An append from the log's writer.
#[derive(Debug, Clone, Copy)]
pub struct Append<'a> {
    /// The writer node whose log this is.
    pub writer: &'a str,
    /// The writer's epoch.
    pub epoch: u64,
    /// The incarnation the writer recorded for this replica.
    pub incarnation: [u8; 16],
    /// The lowest ordinal this replica must hold contiguously in the epoch:
    /// the fragment's first, or the trim point for a seeded replacement.
    pub start: u64,
    /// The entry's ordinal.
    pub ordinal: u64,
    /// The writer's last add confirmed, below `ordinal`.
    pub lac: Option<u64>,
    /// The writer's trim point, at most `lac + 1`.
    pub trim: u64,
    /// The log frame.
    pub bytes: &'a [u8],
}

/// A recovery write from a successor, on a sealed epoch.
#[derive(Debug, Clone, Copy)]
pub struct Recover<'a> {
    /// The writer node whose log this is.
    pub writer: &'a str,
    /// The sealed epoch.
    pub epoch: u64,
    /// The incarnation the fragment records for this replica.
    pub incarnation: [u8; 16],
    /// Where an epoch this replica holds nothing of must start: the
    /// successor's first ordinal to recover.
    pub start: u64,
    /// The entry's ordinal.
    pub ordinal: u64,
    /// The log frame, identical to every other copy of it.
    pub bytes: &'a [u8],
}

/// What a seal answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sealed {
    /// The last ordinal held contiguously (or below the trim point).
    pub last: Option<u64>,
    /// The highest last add confirmed the writer sent.
    pub lac: Option<u64>,
    /// The lowest ordinal of the run this replica holds in the epoch, if
    /// it holds the epoch at all.
    pub start: Option<u64>,
    /// The epoch's trim point here (0 when it holds nothing of it).
    pub trim: u64,
    /// This replica's incarnation.
    pub incarnation: [u8; 16],
}

/// What a read answers: each entry's ordinal and its bytes in the
/// caller's buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadAnswer {
    /// Ordinals in order, with their range in the buffer.
    pub entries: Vec<(u64, Range<usize>)>,
    /// Why the read stopped.
    pub end: ReadEnd,
}

struct Inner {
    state: State,
    journal: Journal,
    broken: bool,
    leading: bool,
    /// Groups of records staged so far.
    staged: u64,
    /// Groups of records synced so far.
    synced: u64,
    /// Callers waiting for a sync, and how many the leader waits for.
    #[cfg(test)]
    waiting: u64,
    #[cfg(test)]
    hold_until: u64,
    /// Journal bytes past which appends are refused.
    journal_bytes: u64,
    /// Staged bytes past which a request waits for the group.
    staged_cap: usize,
    /// Groups written and fsynced since open.
    groups: u64,
    /// Entries staged since open.
    entries: u64,
    /// The most bytes ever staged at once.
    #[cfg(test)]
    peak_staged: usize,
}

/// Bounds a replica opens with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Journal bytes past which appends are refused `Full`.
    pub journal_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            journal_bytes: MAX_JOURNAL_BYTES,
        }
    }
}

/// One node's replica of quorum logs.
pub struct QuorumReplica {
    inner: Mutex<Inner>,
    cond: Condvar,
    incarnation: [u8; 16],
    _guard: Box<dyn Send + Sync>,
}

type Guard<'a> = MutexGuard<'a, Inner>;

impl QuorumReplica {
    /// Opens the replica's journal in `disk`, replaying it.
    ///
    /// # Errors
    /// See [`OpenError`].
    pub fn open(disk: Box<dyn Disk>) -> Result<Self, OpenError> {
        Self::open_with(disk, Limits::default())
    }

    /// Opens the replica's journal in `disk` with `limits`, replaying it.
    ///
    /// # Errors
    /// See [`OpenError`].
    pub fn open_with(disk: Box<dyn Disk>, limits: Limits) -> Result<Self, OpenError> {
        let replica = Self::open_segments(disk, SEGMENT_BYTES)?;
        replica.lock().journal_bytes = limits.journal_bytes;
        Ok(replica)
    }

    /// Opens with segments rolling past `segment_bytes`.
    pub(crate) fn open_segments(
        disk: Box<dyn Disk>,
        segment_bytes: u64,
    ) -> Result<Self, OpenError> {
        let opened = replay::open(disk, segment_bytes)?;
        let incarnation = opened.journal.incarnation;
        let inner = Inner {
            state: opened.state,
            journal: opened.journal,
            broken: false,
            leading: false,
            staged: 0,
            synced: 0,
            #[cfg(test)]
            waiting: 0,
            #[cfg(test)]
            hold_until: 0,
            journal_bytes: MAX_JOURNAL_BYTES,
            staged_cap: MAX_STAGED,
            groups: 0,
            entries: 0,
            #[cfg(test)]
            peak_staged: 0,
        };
        Ok(Self {
            inner: Mutex::new(inner),
            cond: Condvar::new(),
            incarnation,
            _guard: opened.guard,
        })
    }

    /// This replica's incarnation id.
    pub fn incarnation(&self) -> [u8; 16] {
        self.incarnation
    }

    /// Appends an entry.
    ///
    /// # Errors
    /// See [`Refusal`].
    pub fn append(&self, a: &Append<'_>) -> Result<(), Refusal> {
        if a.incarnation != self.incarnation {
            return Err(Refusal::WrongIncarnation);
        }
        let req = PutReq {
            writer: a.writer,
            epoch: a.epoch,
            start: a.start,
            ordinal: a.ordinal,
            lac: a.lac,
            trim: a.trim,
            len: a.bytes.len(),
            recover: false,
        };
        self.put(&req, a.bytes)
    }

    /// Writes a recovered entry into a sealed epoch.
    ///
    /// # Errors
    /// See [`Refusal`].
    pub fn recover(&self, r: &Recover<'_>) -> Result<(), Refusal> {
        if r.incarnation != self.incarnation {
            return Err(Refusal::WrongIncarnation);
        }
        let req = PutReq {
            writer: r.writer,
            epoch: r.epoch,
            start: r.start,
            ordinal: r.ordinal,
            lac: None,
            trim: 0,
            len: r.bytes.len(),
            recover: true,
        };
        self.put(&req, r.bytes)
    }

    /// Seals `epoch` of `writer`: appends at or below it are refused from
    /// now on, durably.
    ///
    /// # Errors
    /// See [`Refusal`].
    pub fn seal(&self, writer: &str, epoch: u64) -> Result<Sealed, Refusal> {
        let mut g = self.lock();
        loop {
            if g.broken {
                return Err(Refusal::Broken);
            }
            let plan = match decide::seal(&g.state, writer, epoch) {
                Ok(plan) => plan,
                Err(refusal) => return self.answer(g, Err(refusal)),
            };
            if let Some(meta) = plan.writer {
                match self.room(g, 512) {
                    Ok((next, true)) => g = next,
                    Ok((next, false)) => {
                        g = next;
                        continue;
                    }
                    Err(refusal) => return Err(refusal),
                }
                g.journal.stage(&Record::Epoch { writer, meta });
                g.state.set_writer(writer, meta);
                self.staged(&mut g);
            }
            let sealed = Sealed {
                last: plan.last,
                lac: plan.lac,
                start: plan.start,
                trim: plan.trim,
                incarnation: self.incarnation,
            };
            return self.answer(g, Ok(sealed));
        }
    }

    /// Reads entries of a sealed epoch into `out`; `range.to` is the
    /// epoch's closed last entry, which the replica does not know.
    ///
    /// # Errors
    /// See [`Refusal`].
    pub fn read(&self, range: &ReadRange<'_>, out: &mut Vec<u8>) -> Result<ReadAnswer, Refusal> {
        self.read_inner(range, out, false)
    }

    /// The same read on an epoch still open: only for the writer's own
    /// copy, in process (resends and seeding a replacement), never served
    /// to another node.
    ///
    /// # Errors
    /// See [`Refusal`].
    pub fn read_live(
        &self,
        range: &ReadRange<'_>,
        out: &mut Vec<u8>,
    ) -> Result<ReadAnswer, Refusal> {
        self.read_inner(range, out, true)
    }

    fn put(&self, req: &PutReq<'_>, bytes: &[u8]) -> Result<(), Refusal> {
        let (g, decided) = self.put_staged(self.lock(), req, bytes);
        match decided {
            Ok(()) => {
                let target = g.staged;
                self.synced(g, target).map(drop)
            }
            Err(Refusal::Broken) => Err(Refusal::Broken),
            Err(refusal) => self.answer(g, Err(refusal)),
        }
    }

    /// Decides one entry and stages its records, without waiting for their
    /// sync: the caller answers only once everything staged is synced.
    fn put_staged<'a>(
        &'a self,
        mut g: Guard<'a>,
        req: &PutReq<'_>,
        bytes: &[u8],
    ) -> (Guard<'a>, Result<(), Refusal>) {
        let crc = crc32fast::hash(bytes);
        // An ordinal whose stored bytes were compared equal: its bytes never
        // change, even when compaction moves them.
        let mut compared = false;
        loop {
            if g.broken {
                return (g, Err(Refusal::Broken));
            }
            let plan = match decide::put(&g.state, req) {
                Ok(plan) => plan,
                Err(refusal) => return (g, Err(refusal)),
            };
            if let Put::Held(loc) = plan.put
                && !compared
            {
                if loc.len as usize != bytes.len() || loc.crc != crc {
                    return (g, Err(Refusal::Mismatch));
                }
                g = match self.same_bytes(g, loc, bytes) {
                    (g, Ok(true)) => g,
                    (g, Ok(false)) => return (g, Err(Refusal::Mismatch)),
                    (g, Err(refusal)) => return (g, Err(refusal)),
                };
                compared = true;
                continue;
            }
            let need = codec::entry_prefix(req.writer)
                .saturating_add(bytes.len())
                .saturating_add(1024);
            if plan.put == Put::Hold
                && g.journal.total.saturating_add(need as u64) > g.journal_bytes
            {
                return (g, Err(Refusal::Full));
            }
            if plan.writer.is_some() || plan.raise || plan.put == Put::Hold {
                match self.room(g, need) {
                    Ok((next, true)) => g = next,
                    Ok((next, false)) => {
                        g = next;
                        continue;
                    }
                    Err(refusal) => return (self.lock(), Err(refusal)),
                }
            }
            let PutReq {
                writer,
                epoch,
                start,
                ordinal,
                lac,
                trim,
                ..
            } = *req;
            if let Some(meta) = plan.writer {
                g.journal.stage(&Record::Epoch { writer, meta });
                g.state.set_writer(writer, meta);
            }
            if plan.put == Put::Hold {
                let entry = Record::Entry {
                    writer,
                    epoch,
                    ordinal,
                    start,
                    lac,
                    trim,
                    bytes,
                };
                if let Some(loc) = g.journal.stage(&entry) {
                    g.state.hold(writer, epoch, ordinal, start, lac, trim, loc);
                    g.entries = g.entries.saturating_add(1);
                }
            }
            if plan.raise {
                g.journal.stage(&Record::Raise {
                    writer,
                    epoch,
                    lac,
                    trim,
                });
                g.state.raise(writer, epoch, lac, trim);
            }
            if plan.writer.is_some() || plan.raise || plan.put == Put::Hold {
                self.staged(&mut g);
            }
            return (g, Ok(()));
        }
    }

    /// Compares an entry's stored bytes with `bytes`, once everything
    /// staged before is synced (the entry may still be staged), reading
    /// outside the lock with its segment pinned.
    fn same_bytes<'a>(
        &'a self,
        mut g: Guard<'a>,
        loc: Loc,
        bytes: &[u8],
    ) -> (Guard<'a>, Result<bool, Refusal>) {
        g.journal.pin(loc.seg);
        let file = g.journal.segs.get(&loc.seg).cloned();
        let target = g.staged;
        let same = match self.synced(g, target) {
            Ok(g) => {
                drop(g);
                file.ok_or(Refusal::Corrupt).and_then(|file| {
                    // ALLOC: loc.len, at most MAX_FRAME (checked equal to the request's length).
                    let mut stored = vec![0; loc.len as usize];
                    Journal::read_entry(&*file, loc, &mut stored).map_err(|_| Refusal::Corrupt)?;
                    Ok(stored == bytes)
                })
            }
            Err(refusal) => Err(refusal),
        };
        let mut g = self.lock();
        g.journal.unpin(loc.seg);
        (g, same)
    }

    fn lock(&self) -> Guard<'_> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lowers the journal and entry bounds.
    #[cfg(test)]
    pub(crate) fn set_bounds(&self, journal_bytes: u64, entries: usize) {
        let mut g = self.lock();
        g.journal_bytes = journal_bytes;
        g.state.max_entries = entries;
    }

    /// Bytes staged now, and callers waiting for a sync now.
    #[cfg(test)]
    pub(crate) fn pending(&self) -> (usize, u64) {
        let g = self.lock();
        (g.journal.staged.len(), g.waiting)
    }

    /// Lowers the staging cap; the most bytes staged at once so far.
    #[cfg(test)]
    pub(crate) fn staging(&self, cap: Option<usize>) -> usize {
        let mut g = self.lock();
        if let Some(cap) = cap {
            g.staged_cap = cap;
        }
        g.peak_staged
    }

    /// Holds every leader until `n` callers wait for a sync (0 releases).
    #[cfg(test)]
    pub(crate) fn hold_leader_until(&self, n: u64) {
        self.lock().hold_until = n;
        self.cond.notify_all();
    }
}
