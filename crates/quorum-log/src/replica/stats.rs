//! A replica's counts, for node stats.

use super::QuorumReplica;

/// A replica's counts now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stats {
    /// Journal bytes on disk.
    pub journal_bytes: u64,
    /// Journal segments.
    pub segments: usize,
    /// Live entries indexed.
    pub live_entries: usize,
    /// Writers known.
    pub writers: usize,
    /// Groups written and fsynced since open.
    pub groups: u64,
    /// Entries staged since open.
    pub entries: u64,
    /// Whether a failed write broke the journal.
    pub broken: bool,
}

impl QuorumReplica {
    /// The replica's counts now.
    pub fn stats(&self) -> Stats {
        let g = self.lock();
        Stats {
            journal_bytes: g.journal.total,
            segments: g.journal.segs.len(),
            live_entries: g.state.entries,
            writers: g.state.writers.len(),
            groups: g.groups,
            entries: g.entries,
            broken: g.broken,
        }
    }
}
