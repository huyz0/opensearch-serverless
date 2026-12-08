//! The segmented journal: where records go, rolling to a new segment,
//! deleting dead ones and reading entries back. Opening and replay are in
//! [`crate::replay`]. Every method here runs under the replica's lock;
//! only the leader's write and fsync of a taken group run outside it.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::sync::Arc;

use crate::codec::{self, Record};
use crate::disk::{Disk, DiskFile};
use crate::state::{Loc, State};

/// The size past which a segment rolls.
pub const SEGMENT_BYTES: u64 = 64 << 20;
/// Bytes staged for the next group, past which a request waits.
pub const MAX_STAGED: usize = 64 << 20;
/// Bytes of journal a node keeps before refusing appends with `Full`.
pub const MAX_JOURNAL_BYTES: u64 = 64 << 30;

// Offsets within a segment fit the index's `u32`: a segment rolls before a
// record would pass `SEGMENT_BYTES`, and one record is at most `MAX_RECORD`.
const _: () = assert!(SEGMENT_BYTES + (crate::codec::MAX_RECORD as u64) < u32::MAX as u64);

/// A segment's file name.
pub(crate) fn segment_name(seq: u64) -> String {
    format!("{seq:020}.seg")
}

/// A segment's sequence number from its file name.
pub(crate) fn segment_seq(name: &str) -> Option<u64> {
    let digits = name.strip_suffix(".seg")?;
    (digits.len() == 20).then(|| digits.parse().ok()).flatten()
}

/// A group taken by the leader: bytes to append to `file`.
pub(crate) struct Group {
    pub file: Arc<dyn DiskFile>,
    /// The file's length before the group: cut back to it on a failure.
    pub at: u64,
    pub bytes: Vec<u8>,
}

/// The journal's files and positions.
pub(crate) struct Journal {
    pub disk: Box<dyn Disk>,
    pub incarnation: [u8; 16],
    /// Every segment, oldest first.
    pub segs: BTreeMap<u64, Arc<dyn DiskFile>>,
    /// The segment written to.
    pub current: u64,
    /// The current segment's length once every staged byte is written.
    pub end: u64,
    /// Bytes across every segment, staged included.
    pub total: u64,
    /// Bytes staged for the next group.
    pub staged: Vec<u8>,
    /// Segments with reads in flight: never deleted meanwhile.
    pub pins: HashMap<u64, usize>,
    /// The size past which a segment rolls ([`SEGMENT_BYTES`]; smaller in
    /// tests).
    pub segment_bytes: u64,
}

impl Journal {
    /// Whether a record of `len` bytes needs a new segment first.
    pub(crate) fn needs_roll(&self, len: usize) -> bool {
        self.end.saturating_add(len as u64) > self.segment_bytes
    }

    /// Stages a record; for an entry, where its frame bytes will be.
    pub(crate) fn stage(&mut self, record: &Record<'_>) -> Option<Loc> {
        let at = self.end;
        let before = self.staged.len();
        codec::encode(&mut self.staged, record);
        let len = self.staged.len().saturating_sub(before) as u64;
        self.end = self.end.saturating_add(len);
        self.total = self.total.saturating_add(len);
        match record {
            Record::Entry { writer, bytes, .. } => Some(Loc {
                seg: self.current,
                offset: u32::try_from(at.saturating_add(codec::entry_prefix(writer) as u64))
                    .unwrap_or(u32::MAX),
                len: u32::try_from(bytes.len()).unwrap_or(u32::MAX),
                crc: crc32fast::hash(bytes),
            }),
            _ => None,
        }
    }

    /// Takes the staged bytes as the next group, if any.
    pub(crate) fn take(&mut self) -> Option<Group> {
        if self.staged.is_empty() {
            return None;
        }
        let file = self.segs.get(&self.current)?.clone();
        let at = self.end.saturating_sub(self.staged.len() as u64);
        Some(Group {
            file,
            at,
            bytes: std::mem::take(&mut self.staged),
        })
    }

    /// Starts a new segment holding `state`'s snapshot, synced with its
    /// directory entry before it is used. Only with nothing staged or in
    /// flight, so no snapshot claims a record the old segment lacks.
    ///
    /// # Errors
    /// The disk failed: the journal must be treated as broken.
    pub(crate) fn roll(&mut self, state: &State) -> io::Result<()> {
        let seq = self.current.saturating_add(1);
        let file = self.disk.open(&segment_name(seq), true)?;
        let mut bytes = Vec::new();
        codec::encode(
            &mut bytes,
            &Record::Header {
                incarnation: self.incarnation,
                seq,
            },
        );
        codec::encode(&mut bytes, &Record::Snapshot(state.snapshot()));
        file.append(&bytes)?;
        file.sync()?;
        self.disk.sync_dir()?;
        self.segs.insert(seq, file);
        self.current = seq;
        self.end = bytes.len() as u64;
        self.total = self.total.saturating_add(self.end);
        Ok(())
    }

    /// Deletes every segment older than the current one that holds no
    /// live entry and has no read in flight; the current segment's
    /// snapshot covers everything else they held.
    ///
    /// # Errors
    /// The disk failed: the journal must be treated as broken.
    pub(crate) fn delete_dead(&mut self, state: &State) -> io::Result<usize> {
        let dead: Vec<u64> = self
            .segs
            .keys()
            .copied()
            .filter(|&s| {
                s < self.current && !state.live.contains_key(&s) && !self.pins.contains_key(&s)
            })
            .collect();
        for &seq in &dead {
            let len = self.segs.get(&seq).map_or(Ok(0), |f| f.len())?;
            self.disk.remove(&segment_name(seq))?;
            self.segs.remove(&seq);
            self.total = self.total.saturating_sub(len);
        }
        if !dead.is_empty() {
            self.disk.sync_dir()?;
        }
        Ok(dead.len())
    }

    /// The oldest segment worth compacting: older than the current one,
    /// with live bytes under a quarter of a segment.
    pub(crate) fn compactable(&self, state: &State) -> Option<u64> {
        state
            .live
            .iter()
            .find(|&(&s, live)| {
                s < self.current
                    && live.bytes.saturating_mul(4) < self.segment_bytes
                    && !self.pins.contains_key(&s)
            })
            .map(|(&s, _)| s)
    }

    /// Keeps `seg` from deletion until [`Journal::unpin`].
    pub(crate) fn pin(&mut self, seg: u64) {
        let pins = self.pins.entry(seg).or_default();
        *pins = pins.saturating_add(1);
    }

    /// Lets `seg` go again.
    pub(crate) fn unpin(&mut self, seg: u64) {
        if let Some(n) = self.pins.get_mut(&seg) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.pins.remove(&seg);
            }
        }
    }

    /// Reads an entry's frame bytes into `out`, checked against its CRC.
    ///
    /// # Errors
    /// `InvalidData` if the bytes do not check; others if the disk failed.
    pub(crate) fn read_entry(file: &dyn DiskFile, loc: Loc, out: &mut [u8]) -> io::Result<()> {
        file.read_at(u64::from(loc.offset), out)?;
        if crc32fast::hash(out) != loc.crc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "entry does not check",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_names_round_trip_and_others_are_not_segments() {
        assert_eq!(segment_seq(&segment_name(42)), Some(42));
        assert_eq!(segment_seq("42.seg"), None);
        assert_eq!(segment_seq("incarnation"), None);
        assert_eq!(segment_seq("0000000000000000004x.seg"), None);
    }
}
