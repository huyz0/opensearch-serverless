//! What a replica holds, in memory: each writer's floor and highest epoch,
//! each live epoch's run, and where each entry is in the journal (never
//! its bytes). Decisions live in [`crate::decide`]; this module only
//! applies records, the same way for a request and for replay.

use std::collections::{BTreeMap, HashMap, VecDeque};

/// A writer's fencing state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WriterMeta {
    /// The highest epoch the writer appended at.
    pub highest: Option<u64>,
    /// The highest epoch sealed: appends at or below it are refused.
    pub floor: Option<u64>,
}

/// One epoch's run at this replica.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EpochMeta {
    /// The lowest ordinal held contiguously, set by the first entry.
    pub start: u64,
    /// The last ordinal held contiguously.
    pub last: u64,
    /// The highest last-add-confirmed the writer sent.
    pub lac: Option<u64>,
    /// The highest trim point the writer sent: ordinals below it are gone.
    pub trim: u64,
}

impl EpochMeta {
    /// The lowest ordinal still held.
    pub(crate) fn base(&self) -> u64 {
        self.start.max(self.trim)
    }
}

/// Where an entry's frame bytes are in the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Loc {
    /// The segment's sequence number.
    pub seg: u64,
    /// Offset of the frame bytes in the segment.
    pub offset: u32,
    /// Length of the frame bytes.
    pub len: u32,
    /// CRC-32 of the frame bytes.
    pub crc: u32,
}

/// An entry slot, as the index keeps it.
pub(crate) type Slot = Option<Loc>;

/// One live epoch.
#[derive(Debug, Clone)]
pub(crate) struct Epoch {
    pub meta: EpochMeta,
    /// Ordinal of `slots[0]`.
    base: u64,
    slots: VecDeque<Slot>,
}

impl Epoch {
    /// Where `ordinal` is held, if it is.
    pub(crate) fn loc(&self, ordinal: u64) -> Option<Loc> {
        let i = usize::try_from(ordinal.checked_sub(self.base)?).ok()?;
        self.slots.get(i).copied().flatten()
    }
}

/// A writer's state.
#[derive(Debug, Clone, Default)]
pub(crate) struct Writer {
    pub meta: WriterMeta,
    /// What the writer's register no longer lists, as of the last forget.
    pub forgot: Option<Forgot>,
    pub epochs: BTreeMap<u64, Epoch>,
}

/// Epochs a writer's register no longer lists: every epoch at or below
/// `through` but those in `kept`. Such an epoch is never held again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Forgot {
    /// The register floor the forget was decided at.
    pub through: u64,
    /// The epochs at or below `through` the register listed, ascending
    /// (at most `MAX_LISTED`).
    pub kept: Vec<u64>,
}

impl Forgot {
    /// Whether `epoch` is one the register dropped.
    pub(crate) fn dropped(&self, epoch: u64) -> bool {
        epoch <= self.through && self.kept.binary_search(&epoch).is_err()
    }
}

/// Live entries and bytes in one segment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Live {
    pub entries: u64,
    pub bytes: u64,
}

/// One moved-or-kept entry, for compaction.
pub(crate) struct Held {
    pub writer: Box<str>,
    pub epoch: u64,
    pub ordinal: u64,
    pub loc: Loc,
}

/// Everything a replica holds in memory.
#[derive(Debug, Default)]
pub(crate) struct State {
    pub writers: HashMap<Box<str>, Writer>,
    /// Live entries across every writer.
    pub entries: usize,
    /// Live entries by segment.
    pub live: BTreeMap<u64, Live>,
    /// Live entries past which appends are refused (`MAX_ENTRIES`;
    /// smaller in tests). Zero means the default.
    pub max_entries: usize,
}

impl State {
    /// A writer's state, if known.
    pub(crate) fn writer(&self, name: &str) -> Option<&Writer> {
        self.writers.get(name)
    }

    /// Sets a writer's floor and highest epoch.
    pub(crate) fn set_writer(&mut self, name: &str, meta: WriterMeta) {
        self.writer_mut(name).meta = meta;
    }

    /// Applies a snapshot's state for one writer: metadata replaces what
    /// replay had, and so does the epoch set (an epoch it does not list
    /// was forgotten, and goes with the entries replay placed for it);
    /// entries already placed for a listed epoch are kept.
    pub(crate) fn snapshot_writer(&mut self, w: &crate::codec::WriterSnapshot<'_>) {
        let name = w.name;
        self.writer_mut(name).meta = w.meta;
        // ALLOC: at most the writer's live epochs (MAX_EPOCHS when decided).
        let gone: Vec<u64> = self.writers.get(name).map_or_else(Vec::new, |held| {
            held.epochs
                .keys()
                .copied()
                .filter(|e| !w.epochs.iter().any(|(listed, _)| listed == e))
                .collect()
        });
        self.forget(name, w.forgot.clone(), &gone);
        for &(epoch, m) in &w.epochs {
            let created = self.epoch_mut(name, epoch, m);
            created.meta = m;
            self.drop_below(name, epoch);
        }
    }

    /// Drops `epochs` of a writer with every entry held in them, and sets
    /// what its register no longer lists; the writer itself is kept, even
    /// with no epoch left (its fencing state outlives its epochs).
    pub(crate) fn forget(&mut self, name: &str, forgot: Option<Forgot>, epochs: &[u64]) {
        let w = self.writer_mut(name);
        if forgot.is_some() {
            w.forgot = forgot;
        }
        for epoch in epochs {
            let removed = self
                .writers
                .get_mut(name)
                .and_then(|w| w.epochs.remove(epoch));
            for loc in removed.into_iter().flat_map(|e| e.slots).flatten() {
                self.unlive(loc);
                self.entries = self.entries.saturating_sub(1);
            }
        }
    }

    /// Holds an entry at `loc`, raising the epoch's `last`, `lac` and trim.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn hold(
        &mut self,
        name: &str,
        epoch: u64,
        ordinal: u64,
        start: u64,
        lac: Option<u64>,
        trim: u64,
        loc: Loc,
    ) {
        let fresh = EpochMeta {
            start,
            last: ordinal,
            lac,
            trim,
        };
        let e = self.epoch_mut(name, epoch, fresh);
        e.meta.last = e.meta.last.max(ordinal);
        e.meta.lac = e.meta.lac.max(lac);
        let raised = trim > e.meta.trim;
        e.meta.trim = e.meta.trim.max(trim);
        if raised {
            // Free what the raised trim drops before placing the entry: a
            // jump over a long gap must not lay a slot for each entry in it.
            self.drop_below(name, epoch);
        }
        let Some(e) = self
            .writers
            .get_mut(name)
            .and_then(|w| w.epochs.get_mut(&epoch))
        else {
            return;
        };
        let mut freed = None;
        let mut added = false;
        if ordinal >= e.meta.base() {
            if e.slots.is_empty() {
                e.base = ordinal;
            }
            while ordinal < e.base {
                e.slots.push_front(None);
                e.base = e.base.saturating_sub(1);
            }
            let i = usize::try_from(ordinal.saturating_sub(e.base)).unwrap_or(usize::MAX);
            while e.slots.len() <= i {
                e.slots.push_back(None);
            }
            if let Some(slot) = e.slots.get_mut(i) {
                freed = slot.replace(loc);
                added = true;
            }
        }
        if let Some(old) = freed {
            self.unlive(old);
        } else if added {
            self.entries = self.entries.saturating_add(1);
        }
        if added {
            let live = self.live.entry(loc.seg).or_default();
            live.entries = live.entries.saturating_add(1);
            live.bytes = live.bytes.saturating_add(u64::from(loc.len));
        }
        self.drop_below(name, epoch);
    }

    /// Raises an epoch's `lac` and trim.
    pub(crate) fn raise(&mut self, name: &str, epoch: u64, lac: Option<u64>, trim: u64) {
        let Some(e) = self
            .writers
            .get_mut(name)
            .and_then(|w| w.epochs.get_mut(&epoch))
        else {
            return;
        };
        e.meta.lac = e.meta.lac.max(lac);
        e.meta.trim = e.meta.trim.max(trim);
        self.drop_below(name, epoch);
    }

    /// The first ordinal of a live epoch's run that is not held, if any:
    /// after replay every epoch must hold all of `[base, last]`.
    pub(crate) fn first_hole(&self) -> Option<(Box<str>, u64, u64)> {
        for (name, w) in &self.writers {
            for (&epoch, e) in &w.epochs {
                let mut o = e.meta.base();
                while o <= e.meta.last {
                    if e.loc(o).is_none() {
                        return Some((name.clone(), epoch, o));
                    }
                    let Some(next) = o.checked_add(1) else { break };
                    o = next;
                }
            }
        }
        None
    }

    /// Every writer's state, for a segment's snapshot.
    pub(crate) fn snapshot(&self) -> Vec<crate::codec::WriterSnapshot<'_>> {
        let mut out: Vec<_> = self
            .writers
            .iter()
            .map(|(name, w)| crate::codec::WriterSnapshot {
                name,
                meta: w.meta,
                forgot: w.forgot.clone(),
                epochs: w.epochs.iter().map(|(&n, e)| (n, e.meta)).collect(),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(b.name));
        out
    }

    /// Live epochs across every writer.
    pub(crate) fn epochs_of(&self, name: &str) -> usize {
        self.writers.get(name).map_or(0, |w| w.epochs.len())
    }

    /// Every live entry in segment `seg`.
    pub(crate) fn held_in(&self, seg: u64) -> Vec<Held> {
        let mut out = Vec::new();
        for (name, w) in &self.writers {
            for (&epoch, e) in &w.epochs {
                for (i, slot) in e.slots.iter().enumerate() {
                    if let Some(loc) = slot.filter(|l| l.seg == seg) {
                        let ordinal = e.base.saturating_add(i as u64);
                        out.push(Held {
                            writer: name.clone(),
                            epoch,
                            ordinal,
                            loc,
                        });
                    }
                }
            }
        }
        out
    }

    fn writer_mut(&mut self, name: &str) -> &mut Writer {
        if !self.writers.contains_key(name) {
            self.writers.insert(name.into(), Writer::default());
        }
        self.writers.get_mut(name).expect("inserted above")
    }

    fn epoch_mut(&mut self, name: &str, epoch: u64, fresh: EpochMeta) -> &mut Epoch {
        let w = self.writer_mut(name);
        w.epochs.entry(epoch).or_insert_with(|| Epoch {
            meta: fresh,
            base: fresh.base(),
            slots: VecDeque::new(),
        })
    }

    fn drop_below(&mut self, name: &str, epoch: u64) {
        let Some(e) = self
            .writers
            .get_mut(name)
            .and_then(|w| w.epochs.get_mut(&epoch))
        else {
            return;
        };
        let base = e.meta.base();
        let mut freed = Vec::new();
        while e.base < base {
            if let Some(Some(loc)) = e.slots.pop_front() {
                freed.push(loc);
            }
            e.base = e.base.saturating_add(1);
            if e.slots.is_empty() {
                e.base = base;
            }
        }
        for loc in freed {
            self.unlive(loc);
            self.entries = self.entries.saturating_sub(1);
        }
    }

    fn unlive(&mut self, loc: Loc) {
        if let Some(live) = self.live.get_mut(&loc.seg) {
            live.entries = live.entries.saturating_sub(1);
            live.bytes = live.bytes.saturating_sub(u64::from(loc.len));
            if live.entries == 0 {
                self.live.remove(&loc.seg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(seg: u64, offset: u32) -> Loc {
        Loc {
            seg,
            offset,
            len: 10,
            crc: 0,
        }
    }

    #[test]
    fn a_slot_is_at_most_32_bytes() {
        assert!(std::mem::size_of::<Slot>() <= 32);
    }

    #[test]
    fn trim_drops_entries_and_their_segment_counts() {
        let mut s = State::default();
        for o in 0..4 {
            s.hold("w", 1, o, 0, o.checked_sub(1), 0, loc(1, o as u32));
        }
        assert_eq!(s.entries, 4);
        s.raise("w", 1, Some(3), 3);
        assert_eq!(s.entries, 1);
        assert_eq!(
            s.live.get(&1),
            Some(&Live {
                entries: 1,
                bytes: 10
            })
        );
        let e = &s.writers["w"].epochs[&1];
        assert_eq!((e.loc(2), e.loc(3)), (None, Some(loc(1, 3))));
        s.raise("w", 1, Some(3), 4);
        assert!(s.live.is_empty());
        assert_eq!(s.writers["w"].epochs[&1].meta.last, 3);
    }

    #[test]
    fn replay_out_of_order_fills_slots_and_a_move_frees_the_old_segment() {
        let mut s = State::default();
        s.snapshot_writer(&crate::codec::WriterSnapshot {
            name: "w",
            meta: WriterMeta::default(),
            forgot: None,
            epochs: vec![(
                1,
                EpochMeta {
                    start: 0,
                    last: 2,
                    lac: None,
                    trim: 0,
                },
            )],
        });
        s.hold("w", 1, 2, 0, None, 0, loc(8, 0));
        assert_eq!(s.first_hole(), Some(("w".into(), 1, 0)));
        s.hold("w", 1, 0, 0, None, 0, loc(7, 0));
        s.hold("w", 1, 1, 0, None, 0, loc(7, 20));
        assert_eq!(s.first_hole(), None);
        s.hold("w", 1, 0, 0, None, 0, loc(9, 0));
        s.hold("w", 1, 1, 0, None, 0, loc(9, 20));
        assert!(!s.live.contains_key(&7));
        assert_eq!(s.entries, 3);
        assert_eq!(s.held_in(9).len(), 2);
    }
}
