//! Runs: consecutive entries of one writer's epoch decided in order, the
//! first refusal ending the run, and one wait for the sync of everything
//! staged, so a run of n entries shares one group.

use super::QuorumReplica;
use crate::codec::MAX_FRAME;
use crate::decide::{MAX_NUMBER, PutReq};
use crate::error::Refusal;

/// The most entries in one run.
pub const MAX_RUN_ENTRIES: usize = 256;
/// The most frame bytes in one run: one frame of [`MAX_FRAME`] fits alone.
pub const MAX_RUN_BYTES: usize = MAX_FRAME;

/// Consecutive entries of one writer's epoch, from `first`.
#[derive(Debug, Clone, Copy)]
pub struct Run<'a> {
    /// The writer node whose log this is.
    pub writer: &'a str,
    /// The writer's epoch (a sealed one for a recover).
    pub epoch: u64,
    /// The incarnation the writer (or the fragment) records for this replica.
    pub incarnation: [u8; 16],
    /// The lowest ordinal this replica must hold contiguously in the epoch.
    pub start: u64,
    /// The first entry's ordinal; the rest follow it one by one.
    pub first: u64,
    /// The writer's last add confirmed, below `first` (ignored on recover).
    pub lac: Option<u64>,
    /// The writer's trim point. On a recover, the source replica's trim:
    /// every entry below it is published, and a run starting at it may
    /// begin above this replica's last entry (at most `first`).
    pub trim: u64,
    /// The frames, in ordinal order.
    pub frames: &'a [&'a [u8]],
}

/// What a run answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunAnswer {
    /// The last ordinal of the run accepted, if any: every entry from
    /// `first` up to it is held and synced.
    pub through: Option<u64>,
    /// Why the run stopped short, if it did.
    pub refusal: Option<Refusal>,
}

impl QuorumReplica {
    /// Appends a run of entries, waiting for one sync.
    pub fn append_run(&self, run: &Run<'_>) -> RunAnswer {
        self.run(run, false)
    }

    /// Writes a run of recovered entries into a sealed epoch, waiting for
    /// one sync.
    pub fn recover_run(&self, run: &Run<'_>) -> RunAnswer {
        self.run(run, true)
    }

    fn run(&self, run: &Run<'_>, recover: bool) -> RunAnswer {
        let refused = |refusal| RunAnswer {
            through: None,
            refusal: Some(refusal),
        };
        let bytes: usize = run.frames.iter().map(|f| f.len()).sum();
        let count = run.frames.len() as u64;
        if run.frames.is_empty()
            || run.frames.len() > MAX_RUN_ENTRIES
            || bytes > MAX_RUN_BYTES
            || run
                .first
                .checked_add(count.saturating_sub(1))
                .is_none_or(|last| last > MAX_NUMBER)
        {
            return self.refused_after_sync(Refusal::Invalid);
        }
        if recover && run.trim > run.first {
            return self.refused_after_sync(Refusal::Invalid);
        }
        if run.incarnation != self.incarnation {
            return self.refused_after_sync(Refusal::WrongIncarnation);
        }
        let mut g = self.lock();
        let mut through = None;
        let mut refusal = None;
        for (i, frame) in run.frames.iter().enumerate() {
            let req = PutReq {
                writer: run.writer,
                epoch: run.epoch,
                start: run.start,
                ordinal: run.first.saturating_add(i as u64),
                lac: if recover { None } else { run.lac },
                trim: run.trim,
                len: frame.len(),
                recover,
            };
            let (next, decided) = self.put_staged(g, &req, frame);
            g = next;
            match decided {
                Ok(()) => through = Some(req.ordinal),
                Err(r) => {
                    refusal = Some(r);
                    break;
                }
            }
        }
        if refusal == Some(Refusal::Broken) {
            return refused(Refusal::Broken);
        }
        let target = g.staged;
        match self.synced(g, target) {
            Ok(_g) => RunAnswer { through, refusal },
            Err(r) => refused(r),
        }
    }

    /// A refusal decided before the lock, answered once everything staged
    /// is synced, as every answer is.
    fn refused_after_sync(&self, refusal: Refusal) -> RunAnswer {
        let answered = self.answer(self.lock(), Err::<(), _>(refusal));
        RunAnswer {
            through: None,
            refusal: answered.err(),
        }
    }
}
