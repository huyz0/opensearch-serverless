//! Reads: locations decided and segments pinned under the lock, bytes
//! copied from the files into the caller's buffer outside it.

use super::{QuorumReplica, ReadAnswer};
use crate::decide::{self, ReadRange};
use crate::error::Refusal;
use crate::journal::Journal;

impl QuorumReplica {
    pub(super) fn read_inner(
        &self,
        range: &ReadRange<'_>,
        out: &mut Vec<u8>,
        live: bool,
    ) -> Result<ReadAnswer, Refusal> {
        let mut g = self.lock();
        if g.broken {
            return Err(Refusal::Broken);
        }
        let (locs, end) = match decide::read(&g.state, range, live) {
            Ok(found) => found,
            Err(refusal) => return self.answer(g, Err(refusal)),
        };
        // ALLOC: one file handle an entry, at most MAX_READ_ENTRIES.
        let mut files = Vec::with_capacity(locs.len());
        for &(_, loc) in &locs {
            let Some(file) = g.journal.segs.get(&loc.seg).cloned() else {
                return self.answer(g, Err(Refusal::Corrupt));
            };
            files.push(file);
        }
        for &(_, loc) in &locs {
            g.journal.pin(loc.seg);
        }
        let target = g.staged;
        let result = self.synced(g, target).map(drop).and_then(|()| {
            let total: usize = locs.iter().map(|(_, l)| l.len as usize).sum();
            out.clear();
            // ALLOC: at most MAX_READ_BYTES plus one entry (decide::read caps it).
            out.try_reserve(total).map_err(|_| Refusal::Full)?;
            // ALLOC: one range an entry, at most MAX_READ_ENTRIES.
            let mut entries = Vec::with_capacity(locs.len());
            for (&(ordinal, loc), file) in locs.iter().zip(&files) {
                let at = out.len();
                out.resize(at.saturating_add(loc.len as usize), 0);
                let slot = out.get_mut(at..).unwrap_or_default();
                Journal::read_entry(&**file, loc, slot).map_err(|_| Refusal::Corrupt)?;
                entries.push((ordinal, at..out.len()));
            }
            Ok(ReadAnswer { entries, end })
        });
        let mut g = self.lock();
        for &(_, loc) in &locs {
            g.journal.unpin(loc.seg);
        }
        result
    }
}
