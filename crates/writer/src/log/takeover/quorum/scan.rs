//! A quorum log's entries as the takeover reader reads them, and the
//! running index derived from them: a quorum entry carries no running
//! index (docs/specs/ebs-quorum-index), so at fence the reader reads every
//! entry's header from entry `L`'s trim point to `L` (headers-only reads,
//! never kept) and builds each
//! shard's runs from their slices. The trim point never decreases and
//! replicas trim only at or below what the writer sent, so the scan covers
//! every unpublished run; entries a replica proves published are jumped
//! over to its trim point (the rest of the epoch, once it is forgotten),
//! and an entry no replica serves fails the fence.
//!
//! Also how a read's answer is kept, and bodies and slices cut from kept
//! entries.

use std::collections::BTreeMap;
use std::sync::Arc;

use oss_format::node_log_format::decode_quorum;
use oss_format::{NodeLogEntry, NodeLogHeader, OrdinalRange, ShardKey, Slice};

use super::super::TakeoverError;
use super::super::entries::Entries;
use super::{Found, Kept, MAX_KEPT, QuorumSource, locked, quorum};
use crate::log::LogError;
use crate::log::store::owned_header;

/// The most runs a derived index holds; past it the fence fails rather
/// than read a partial index. A run is at most one an entry and shard.
pub(super) const MAX_RUNS: usize = 1 << 20;

/// Sets `last`'s index to the runs of every shard in the entries from its
/// trim point to it, and answers the header bytes read for it. `cap`
/// bounds those bytes, as the S3 log's cap bounds the one header it reads;
/// the source's `max_runs` bounds the index. Headers are read in runs and
/// never kept.
pub(super) fn derive(
    source: &QuorumSource,
    epoch: u64,
    last: &mut NodeLogHeader<'static>,
    cap: Option<u64>,
) -> Result<u64, TakeoverError> {
    let max_runs = source.max_runs;
    let mut index = Index::default();
    // The last header, read already, counts toward the cap.
    let mut scanned = last.body_offset;
    let mut ordinal = last.trim_point;
    while ordinal < last.ordinal {
        let run = match source.found(epoch, ordinal, true)? {
            Found::Headers(run) => run,
            // Kept by a take on this reader.
            // ALLOC: one entry's handle.
            Found::Entry(bytes) => vec![(ordinal, bytes)],
            Found::Published { below } => {
                // Proven published below `below`: nothing there to index.
                ordinal = below.max(ordinal.saturating_add(1));
                continue;
            }
        };
        // `found` checks the answer starts at the entry asked; this keeps
        // the scan going forward whatever a replica answered.
        if run.first().map(|(at, _)| *at) != Some(ordinal) {
            return Err(quorum(format_args!(
                "a headers read of epoch {epoch} did not start at entry {ordinal}"
            )));
        }
        for (at, bytes) in run {
            if at >= last.ordinal {
                break;
            }
            let header = decoded(epoch, at, &bytes)?;
            scanned = scanned.saturating_add(header.body_offset);
            if let Some(cap) = cap
                && scanned > cap
            {
                return Err(LogError::HeaderTooLarge {
                    bytes: scanned,
                    cap,
                }
                .into());
            }
            index.add(&header.slices, at, max_runs)?;
            ordinal = at.saturating_add(1);
        }
    }
    index.add(&last.slices, last.ordinal, max_runs)?;
    // ALLOC: one entry a shard with records in the span, bounded by MAX_RUNS.
    last.index = index.runs.into_iter().collect();
    Ok(scanned)
}

/// The header of the quorum entry `bytes`, read at `ordinal` of `epoch`;
/// an entry naming another slot is refused.
pub(super) fn decoded(
    epoch: u64,
    ordinal: u64,
    bytes: &[u8],
) -> Result<NodeLogHeader<'static>, TakeoverError> {
    let header = owned_header(decode_quorum(bytes).map_err(LogError::Format)?);
    if header.ordinal != ordinal {
        return Err(quorum(format_args!(
            "entry {ordinal} of epoch {epoch} names slot {}",
            header.ordinal
        )));
    }
    Ok(header)
}

/// Runs by shard, in the Java's shard order, and how many in all.
#[derive(Default)]
struct Index {
    runs: BTreeMap<ShardKey, Vec<OrdinalRange>>,
    count: usize,
}

impl Index {
    /// Adds `ordinal` to the runs of every shard with a slice in it.
    fn add(
        &mut self,
        slices: &[Slice],
        ordinal: u64,
        max_runs: usize,
    ) -> Result<(), TakeoverError> {
        for slice in slices {
            // A later known name replaces an unknown one, as in the S3 log.
            if slice.shard.index_name.is_some()
                && let Some((key, _)) = self.runs.get_key_value(&slice.shard)
                && key.index_name.is_none()
                && let Some(runs) = self.runs.remove(&slice.shard)
            {
                self.runs.insert(slice.shard.clone(), runs);
            }
            // ALLOC: one entry a shard with records in the span.
            let runs = self.runs.entry(slice.shard.clone()).or_default();
            match runs.last_mut() {
                // Two slices of one shard in one entry (two terms).
                Some(run) if run.to == ordinal => continue,
                Some(run) if run.to.checked_add(1) == Some(ordinal) => run.to = ordinal,
                _ => {
                    if self.count >= max_runs {
                        return Err(quorum(format_args!(
                            "epoch's unpublished span holds over {max_runs} runs"
                        )));
                    }
                    self.count = self.count.saturating_add(1);
                    // ALLOC: one run, at most `max_runs` in all.
                    runs.push(OrdinalRange {
                        from: ordinal,
                        to: ordinal,
                    });
                }
            }
        }
        Ok(())
    }
}

impl Entries for QuorumSource {
    fn read_entry(
        &self,
        epoch: u64,
        ordinal: u64,
    ) -> Result<Option<NodeLogEntry<'static>>, TakeoverError> {
        let Some(bytes) = self.entry(epoch, ordinal)? else {
            return Ok(None);
        };
        Ok(Some(NodeLogEntry::Records(decoded(
            epoch, ordinal, &bytes,
        )?)))
    }

    fn reading_run(&self, epoch: u64, run: OrdinalRange) {
        self.reading(epoch, run);
    }

    fn read_body(&self, epoch: u64, header: &NodeLogHeader<'_>) -> Result<Vec<u8>, TakeoverError> {
        self.bytes_of(epoch, header, 0, header.body_length())
    }

    fn read_slice(
        &self,
        epoch: u64,
        header: &NodeLogHeader<'_>,
        slice: &Slice,
    ) -> Result<Vec<u8>, TakeoverError> {
        if !header.slices.contains(slice) {
            return Err(LogError::OutOfRange("slice").into());
        }
        self.bytes_of(epoch, header, slice.offset, slice.length.into())
    }
}

impl QuorumSource {
    /// Keeps the entries one answer read, one by one from the first, and
    /// answers the first; `None` when the first lies outside `buf`.
    pub(super) fn keep(
        &self,
        epoch: u64,
        entries: &[(u64, std::ops::Range<usize>)],
        buf: &[u8],
    ) -> Option<Arc<[u8]>> {
        let mut kept = locked(&self.kept);
        let mut first = None;
        let (mut want, first_range) = entries.first().map(|(o, r)| (*o, r))?;
        buf.get(first_range.clone())?;
        for (ordinal, range) in entries {
            if *ordinal != want {
                break;
            }
            want = want.saturating_add(1);
            let Some(bytes) = buf.get(range.clone()) else {
                break;
            };
            // ALLOC: one entry's bytes, within MAX_KEPT (or one entry past it, not kept).
            let entry: Arc<[u8]> = Arc::from(bytes);
            if kept.bytes.saturating_add(entry.len()) > MAX_KEPT {
                // Past the bound: what is kept goes, oldest takes first.
                *kept = Kept::default();
            }
            if entry.len() <= MAX_KEPT {
                kept.bytes = kept.bytes.saturating_add(entry.len());
                // Read again (the last entry alone, then in a read-ahead):
                // its earlier copy's bytes come off.
                if let Some(old) = kept.entries.insert((epoch, *ordinal), Arc::clone(&entry)) {
                    kept.bytes = kept.bytes.saturating_sub(old.len());
                }
            }
            first.get_or_insert(entry);
        }
        first
    }

    fn bytes_of(
        &self,
        epoch: u64,
        header: &NodeLogHeader<'_>,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, TakeoverError> {
        let entry = self.entry(epoch, header.ordinal)?.ok_or_else(|| {
            quorum(format_args!(
                "entry {} of epoch {epoch} is gone",
                header.ordinal
            ))
        })?;
        let start = header
            .body_offset
            .checked_add(offset)
            .and_then(|s| usize::try_from(s).ok());
        let end = start.and_then(|s| usize::try_from(length).ok().and_then(|l| s.checked_add(l)));
        let bytes = start
            .zip(end)
            .and_then(|(s, e)| entry.get(s..e))
            .ok_or(LogError::OutOfRange("slice"))?;
        // ALLOC: one body or slice, at most one entry's bytes (MAX_FRAME).
        Ok(bytes.to_vec())
    }
}

/// The leading bytes of a headers read's entries, consecutive from the
/// first; `None` when the first lies outside `buf`.
pub(super) fn run_of(
    entries: &[(u64, std::ops::Range<usize>)],
    buf: &[u8],
) -> Option<Vec<(u64, Arc<[u8]>)>> {
    let (mut want, first) = entries.first().map(|(o, r)| (*o, r))?;
    buf.get(first.clone())?;
    // ALLOC: one entry an answered header, at most MAX_READ_ENTRIES.
    let mut run = Vec::with_capacity(entries.len());
    for (ordinal, range) in entries {
        let Some(bytes) = buf.get(range.clone()).filter(|_| *ordinal == want) else {
            break;
        };
        want = want.saturating_add(1);
        // ALLOC: one header's bytes, within the read's MAX_READ_BYTES.
        run.push((*ordinal, Arc::from(bytes)));
    }
    Some(run)
}
