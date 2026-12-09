//! Reads: locations decided and segments pinned under the lock, bytes
//! copied from the files into the caller's buffer outside it.

use std::sync::Arc;

use super::{QuorumReplica, ReadAnswer};
use crate::decide::{
    self, HEADER_PREFIX_BYTES, MAX_READ_BYTES, READ_ENTRY_OVERHEAD, ReadEnd, ReadRange,
};
use crate::disk::DiskFile;
use crate::error::Refusal;
use crate::journal::Journal;
use crate::state::Loc;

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
            if range.headers {
                return headers(range, &locs, &files, end, out);
            }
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

/// A headers read: each entry read whole into one scratch buffer and
/// checked, its leading bytes up to its header's end copied out, until
/// those bytes (each entry with its overhead) pass `max_bytes` past the
/// first entry.
fn headers(
    range: &ReadRange<'_>,
    locs: &[(u64, Loc)],
    files: &[Arc<dyn DiskFile>],
    end: ReadEnd,
    out: &mut Vec<u8>,
) -> Result<ReadAnswer, Refusal> {
    let max_bytes = range.max_bytes.min(MAX_READ_BYTES);
    out.clear();
    // ALLOC: one entry's bytes at a time, at most MAX_FRAME.
    let mut scratch = Vec::new();
    // ALLOC: one range an entry, at most MAX_READ_ENTRIES.
    let mut entries = Vec::with_capacity(locs.len());
    let mut counted = 0usize;
    for (&(ordinal, loc), file) in locs.iter().zip(files) {
        scratch.clear();
        let len = loc.len as usize;
        scratch.try_reserve(len).map_err(|_| Refusal::Full)?;
        scratch.resize(len, 0);
        Journal::read_entry(&**file, loc, &mut scratch).map_err(|_| Refusal::Corrupt)?;
        let head = header_end(&scratch).min(len);
        counted = counted.saturating_add(head.saturating_add(READ_ENTRY_OVERHEAD));
        if !entries.is_empty() && counted > max_bytes {
            return Ok(ReadAnswer {
                entries,
                end: ReadEnd::More(ordinal),
            });
        }
        let at = out.len();
        // ALLOC: the answer, at most `max_bytes` past the first entry's header.
        out.try_reserve(head).map_err(|_| Refusal::Full)?;
        out.extend_from_slice(scratch.get(..head).unwrap_or_default());
        entries.push((ordinal, at..out.len()));
    }
    Ok(ReadAnswer { entries, end })
}

/// Where an entry's header ends: its prefix plus the length the prefix's
/// last four bytes give; the whole entry when it is shorter or the length
/// is not one.
fn header_end(entry: &[u8]) -> usize {
    let Some(prefix) = entry.first_chunk::<HEADER_PREFIX_BYTES>() else {
        return entry.len();
    };
    let [.., a, b, c, d] = *prefix;
    u32::try_from(i32::from_be_bytes([a, b, c, d]))
        .ok()
        .and_then(|l| usize::try_from(l).ok())
        .map_or(entry.len(), |l| l.saturating_add(HEADER_PREFIX_BYTES))
}
