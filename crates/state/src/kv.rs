//! The state machine: registers in a byte-ordered map, changed only by
//! applying log entries in order. Everything here is deterministic.

use std::collections::BTreeMap;
use std::ops::Bound;

use oss_blob::register::{ABSENT_GENERATION, MAX_REGISTER_VALUE, SwapOutcome, bump_generation};
use oss_blob::store::check_key;

use crate::command::{Op, Query, Reply};
use crate::range::{RangeBug, RangeOp, RangeState};

/// Bytes charged for each register beyond its key and value, as
/// `oss_blob::state::ENTRY_OVERHEAD`.
pub const ENTRY_OVERHEAD: usize = oss_blob::state::ENTRY_OVERHEAD;

const GENERATION_BYTES: usize = 8;

fn charge(key: &str, value_len: usize) -> usize {
    key.len()
        .saturating_add(value_len)
        .saturating_add(ENTRY_OVERHEAD)
}

fn summary(registers: &BTreeMap<String, (u64, Vec<u8>)>, at: &str) -> (u64, u64) {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    let mut n = 0u64;
    for (k, (g, v)) in registers.range::<str, _>((Bound::Included(at), Bound::Unbounded)) {
        for b in k
            .bytes()
            .chain(g.to_le_bytes())
            .chain(v.iter().copied())
            .chain([0xff])
        {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        n = n.saturating_add(1);
    }
    (h, n)
}

// The bounds every range entry is held to before it is proposed, so a
// malformed one never reaches a log.
fn check_range(op: &RangeOp) -> Result<(), &'static str> {
    let bad_key = |k: &str| !k.is_empty() && check_key(k).is_err();
    match op {
        RangeOp::Init { start, end } => {
            if bad_key(start) || end.as_deref().is_some_and(|e| e.is_empty() || bad_key(e)) {
                return Err("invalid range key");
            }
        }
        RangeOp::Split { at, replicas, .. } => {
            if at.is_empty() || bad_key(at) {
                return Err("invalid range key");
            }
            let distinct = replicas
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            if replicas.is_empty()
                || replicas.len() > crate::range::MAX_REPLICAS
                || distinct != replicas.len()
            {
                return Err("bad replicas for a split");
            }
        }
        RangeOp::Shrink { .. } | RangeOp::CancelSplit { .. } => {}
    }
    Ok(())
}

/// The registers a group holds.
#[derive(Debug, Default, Clone)]
pub struct Kv {
    registers: BTreeMap<String, (u64, Vec<u8>)>,
    bytes: usize,
    max_bytes: usize,
    range: Box<RangeState>,
    bug: RangeBug,
    recent: recent::Recent,
}

impl Kv {
    /// An empty store holding at most `max_bytes` of keys, values and
    /// per-register overhead.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            registers: BTreeMap::new(),
            bytes: 0,
            max_bytes,
            range: Box::default(),
            bug: RangeBug::None,
            recent: recent::Recent::default(),
        }
    }

    /// The first key of the upper half when the registers' bytes are cut in
    /// two: the first key at or past half the bytes whose directory (the
    /// key up to its last `/`) differs from the key before it, so one
    /// directory of keys, such as one tenant's, stays whole; the key that
    /// crosses half when none such follows. `None` below two keys, or when
    /// the cut would leave the lower half empty.
    pub fn split_point(&self) -> Option<String> {
        let served = self
            .registers
            .iter()
            .map(|(k, (_, v))| (k, k.len().saturating_add(v.len())));
        let total: usize = served.clone().map(|(_, n)| n).sum();
        let (mut seen, mut crossing, mut prev): (usize, Option<&String>, Option<&String>) =
            (0, None, None);
        for (k, n) in served {
            if seen.saturating_mul(2) >= total && prev.is_some() {
                crossing = crossing.or(Some(k));
                let dir = |s: &str| s.rfind('/').map_or(0, |i| i);
                if prev.is_some_and(|p| p[..dir(p)] != k[..dir(k)]) {
                    return Some(k.clone());
                }
            }
            seen = seen.saturating_add(n);
            prev = Some(k);
        }
        // A huge last register crosses half only at the end: cut before it.
        crossing
            .cloned()
            .or_else(|| prev.filter(|_| self.registers.len() > 1).cloned())
    }

    /// Bytes charged now.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The key range this group serves and the split it is in.
    pub fn range(&self) -> &RangeState {
        &self.range
    }

    /// Plants a fault in the range handling.
    pub fn plant(&mut self, bug: RangeBug) {
        self.bug = bug;
    }

    /// The range as a snapshot records it.
    pub fn range_for_snapshot(&self) -> RangeState {
        let mut r = (*self.range).clone();
        if self.bug == RangeBug::PendingNotSnapshotted {
            r.pending = None;
        }
        r
    }

    /// Sets the range, as a snapshot holds it.
    pub fn set_range(&mut self, range: RangeState) {
        *self.range = range;
    }

    /// A hash and a count of the registers from `at` on: what a split's
    /// cut must hold on every replica.
    pub fn cut_summary(&self, at: &str) -> (u64, u64) {
        summary(&self.registers, at)
    }

    /// The child group's registers while a split is pending: the frozen
    /// keys with their generations, and the range the child starts with
    /// (`epoch` 1, its snapshot's index). `None` when no split is pending
    /// or this replica's frozen keys do not match what the entry fixed.
    pub fn cut_child(&self) -> Option<Self> {
        let p = self.range.pending.as_ref()?;
        if self.cut_summary(&p.at) != (p.digest, p.len) {
            return None;
        }
        let mut child = Self::new(self.max_bytes);
        for (k, (g, v)) in self
            .registers
            .range::<str, _>((Bound::Included(p.at.as_str()), Bound::Unbounded))
        {
            if !child.load(k, *g, v) {
                return None;
            }
        }
        *child.range = RangeState {
            bounded: true,
            start: p.at.clone(),
            end: self.range.end.clone(),
            epoch: 1,
            pending: None,
            used: std::collections::BTreeSet::new(),
        };
        Some(child)
    }

    /// The number of registers.
    pub fn len(&self) -> usize {
        self.registers.len()
    }

    /// Whether no register exists.
    pub fn is_empty(&self) -> bool {
        self.registers.is_empty()
    }

    /// Every register in key order: key, generation, value.
    pub fn iter(&self) -> impl Iterator<Item = (&str, u64, &[u8])> {
        self.registers
            .iter()
            .map(|(k, (g, v))| (k.as_str(), *g, v.as_slice()))
    }

    /// A hash of every register, so a simulation can compare replicas'
    /// state at one index.
    pub fn fingerprint(&self) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        let mut mix = |bytes: &[u8]| {
            for b in bytes {
                h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
            }
        };
        for (k, g, v) in self.iter() {
            mix(k.as_bytes());
            mix(&g.to_le_bytes());
            mix(v);
            mix(&[0xff]);
        }
        mix(&self.range.encode());
        h
    }

    /// Stores a register as a snapshot holds it; false if it would break
    /// the byte bound.
    pub fn load(&mut self, key: &str, generation: u64, value: &[u8]) -> bool {
        let old = self
            .registers
            .get(key)
            .map_or(0, |(_, v)| charge(key, v.len()));
        let after = self
            .bytes
            .saturating_sub(old)
            .saturating_add(charge(key, value.len()));
        if after > self.max_bytes {
            return false;
        }
        // ALLOC: key and value, bounded by `max_bytes`.
        self.registers
            .insert(key.to_owned(), (generation, value.to_vec()));
        self.bytes = after;
        true
    }

    /// Whether `op` passes the checks every replica makes the same way
    /// before it is proposed.
    pub fn check(op: &Op) -> Result<(), &'static str> {
        let (key, value) = match op {
            Op::Noop | Op::Member(_) => return Ok(()),
            Op::Range(range) => return check_range(range),
            Op::Create { key, value, .. } | Op::Swap { key, value, .. } => (key, Some(value)),
            Op::Delete { key, .. } => (key, None),
        };
        if check_key(key).is_err() {
            return Err("invalid key");
        }
        if value.is_some_and(|v| v.len() > MAX_REGISTER_VALUE) {
            return Err("register value too long");
        }
        Ok(())
    }

    /// Applies one entry's operation.
    pub fn apply(&mut self, op: &Op) -> Reply {
        self.apply_at(op, 0)
    }

    /// Applies the entry at log `index`.
    pub fn apply_at(&mut self, op: &Op, index: u64) -> Reply {
        if let Err(why) = Self::check(op) {
            return Reply::Refused(why);
        }
        if let Some(key) = match op {
            Op::Create { key, .. } | Op::Swap { key, .. } | Op::Delete { key, .. } => Some(key),
            _ => None,
        } && let Some(refusal) = self.refuse_key(key)
        {
            return refusal;
        }
        if let Op::Create { key, .. } | Op::Swap { key, .. } | Op::Delete { key, .. } = op {
            self.recent.note(key);
        }
        match op {
            Op::Range(range) => self.apply_range(range, index),
            // A member change is the core's: it took effect when appended.
            Op::Noop | Op::Member(_) => Reply::Done,
            Op::Create { key, value, rand } => {
                if let Some((held, _)) = self.registers.get(key) {
                    return Reply::Swap(SwapOutcome::Conflict(Some(*held)));
                }
                self.put(key, ABSENT_GENERATION, value, *rand)
            }
            Op::Swap {
                key,
                expected,
                value,
                rand,
            } => {
                let held = self.registers.get(key).map(|(g, _)| *g);
                let held_or_absent = held.unwrap_or(ABSENT_GENERATION);
                if held_or_absent != *expected {
                    return Reply::Swap(SwapOutcome::Conflict(Some(held_or_absent)));
                }
                self.put(key, *expected, value, *rand)
            }
            Op::Delete { key, expected } => {
                match self.registers.get(key) {
                    Some((held, _)) if held == expected => {}
                    _ => return Reply::Deleted(false),
                }
                if let Some((_, value)) = self.registers.remove(key) {
                    self.bytes = self.bytes.saturating_sub(charge(key, value.len()));
                }
                Reply::Deleted(true)
            }
        }
    }

    // Why this group does not serve `key` now: outside its bounds, or in
    // the frozen half of a split.
    fn refuse_key(&self, key: &str) -> Option<Reply> {
        if self.range.outside(key) {
            return Some(Reply::WrongRange {
                start: self.range.start.clone(),
                end: self.range.end.clone(),
                epoch: self.range.epoch,
            });
        }
        if self.range.frozen(key) && self.bug != RangeBug::NoFreeze {
            let p = self.range.pending.as_ref()?;
            return Some(Reply::Moving {
                at: p.at.clone(),
                child: p.child,
            });
        }
        None
    }

    // A listing of a prefix every key of which this group does not serve is
    // an error, not an empty page a client would read as "no keys".
    fn refuse_prefix(&self, prefix: &str) -> Option<Reply> {
        let r = &self.range;
        let wholly_outside = r.bounded
            && (r.end.as_deref().is_some_and(|e| prefix >= e)
                || (prefix < r.start.as_str() && !r.start.starts_with(prefix)));
        if wholly_outside || r.frozen(prefix) {
            return self
                .refuse_key(if wholly_outside { "" } else { prefix })
                .or_else(|| {
                    Some(Reply::WrongRange {
                        start: r.start.clone(),
                        end: r.end.clone(),
                        epoch: r.epoch,
                    })
                });
        }
        None
    }

    fn apply_range(&mut self, op: &RangeOp, index: u64) -> Reply {
        let registers = &self.registers;
        let summary = |at: &str| summary(registers, at);
        match self.range.apply(op, index, summary) {
            Err(why) => Reply::Refused(why),
            Ok(None) => Reply::Done,
            Ok(Some(at)) => {
                let gone: Vec<String> = self
                    .registers
                    .range::<str, _>((Bound::Included(at.as_str()), Bound::Unbounded))
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in gone {
                    if let Some((_, v)) = self.registers.remove(&k) {
                        self.bytes = self.bytes.saturating_sub(charge(&k, v.len()));
                    }
                }
                Reply::Done
            }
        }
    }

    fn put(&mut self, key: &str, from: u64, value: &[u8], rand: u64) -> Reply {
        let Ok(generation) = bump_generation(from, rand) else {
            return Reply::Refused("register generation out of range");
        };
        let old = self
            .registers
            .get(key)
            .map_or(0, |(_, v)| charge(key, v.len()));
        let after = self
            .bytes
            .saturating_sub(old)
            .saturating_add(charge(key, value.len()));
        if after > self.max_bytes {
            return Reply::Refused("state store is full");
        }
        // ALLOC: key and value, each bounded by `check` and `max_bytes`.
        self.registers
            .insert(key.to_owned(), (generation, value.to_vec()));
        self.bytes = after;
        Reply::Swap(SwapOutcome::Applied(generation))
    }

    /// Answers a read-only question from the current state.
    pub fn query(&self, query: &Query) -> Reply {
        match query {
            Query::Get { key } => {
                if check_key(key).is_err() {
                    return Reply::Refused("invalid key");
                }
                if let Some(refusal) = self.refuse_key(key) {
                    return refusal;
                }
                Reply::Value(self.registers.get(key).cloned())
            }
            // LIST: a walk of the in-memory map; no store request.
            Query::List {
                prefix,
                start_after,
                max,
            } => {
                if let Some(refusal) = self.refuse_prefix(prefix) {
                    return refusal;
                }
                self.page(prefix, start_after.as_deref(), *max)
            }
            Query::ListValues {
                prefix,
                start_after,
                max_bytes,
            } => {
                if let Some(refusal) = self.refuse_prefix(prefix) {
                    return refusal;
                }
                self.values(prefix, start_after.as_deref(), *max_bytes)
            }
            Query::Range => Reply::Range(self.range.clone()),
            Query::WritePoint => Reply::SplitPoint {
                used: self.bytes as u64,
                max: self.max_bytes as u64,
                at: self.recent.point(),
            },
            Query::SplitPoint => Reply::SplitPoint {
                used: self.bytes as u64,
                max: self.max_bytes as u64,
                // The scan is for a group at least a tenth full, the least a
                // split is asked at.
                at: (self.bytes.saturating_mul(10) >= self.max_bytes)
                    .then(|| self.split_point())
                    .flatten(),
            },
            // The registers do not hold the feed; the replica answers it.
            Query::Changes { .. } | Query::Watch { .. } | Query::Members | Query::Progress => {
                Reply::Refused("the feed and the configuration are the replica's")
            }
        }
    }

    fn page(&self, prefix: &str, start_after: Option<&str>, max: usize) -> Reply {
        let max = max.min(oss_blob::store::MAX_LIST_KEYS);
        if max == 0 {
            return Reply::Refused("a page must hold a key");
        }
        let from = match start_after {
            Some(after) if after >= prefix => Bound::Excluded(after),
            _ => Bound::Included(prefix),
        };
        let mut matching = self
            .registers
            .range::<str, _>((from, Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix))
            .filter(|(k, _)| !self.range.outside(k) && !self.range.frozen(k));
        // ALLOC: at most MAX_LIST_KEYS keys of one page.
        let keys: Vec<(String, u64)> = matching
            .by_ref()
            .take(max)
            .map(|(k, (_, v))| {
                let len =
                    u64::try_from(v.len().saturating_add(GENERATION_BYTES)).unwrap_or(u64::MAX);
                (k.clone(), len)
            })
            .collect();
        Reply::Page {
            keys,
            truncated: matching.next().is_some(),
        }
    }
}

mod recent;
mod values;

#[cfg(test)]
mod tests;
