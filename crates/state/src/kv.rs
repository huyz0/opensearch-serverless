//! The state machine: registers in a byte-ordered map, changed only by
//! applying log entries in order. Everything here is deterministic.

use std::collections::BTreeMap;
use std::ops::Bound;

use oss_blob::register::{ABSENT_GENERATION, MAX_REGISTER_VALUE, SwapOutcome, bump_generation};
use oss_blob::store::check_key;

use crate::command::{Op, Query, Reply};

/// Bytes charged for each register beyond its key and value, as
/// `oss_blob::state::ENTRY_OVERHEAD`.
pub const ENTRY_OVERHEAD: usize = oss_blob::state::ENTRY_OVERHEAD;

const GENERATION_BYTES: usize = 8;

fn charge(key: &str, value_len: usize) -> usize {
    key.len()
        .saturating_add(value_len)
        .saturating_add(ENTRY_OVERHEAD)
}

/// The registers a group holds.
#[derive(Debug, Default, Clone)]
pub struct Kv {
    registers: BTreeMap<String, (u64, Vec<u8>)>,
    bytes: usize,
    max_bytes: usize,
}

impl Kv {
    /// An empty store holding at most `max_bytes` of keys, values and
    /// per-register overhead.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            registers: BTreeMap::new(),
            bytes: 0,
            max_bytes,
        }
    }

    /// Bytes charged now.
    pub fn bytes(&self) -> usize {
        self.bytes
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
        if let Err(why) = Self::check(op) {
            return Reply::Refused(why);
        }
        match op {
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
                Reply::Value(self.registers.get(key).cloned())
            }
            // LIST: a walk of the in-memory map; no store request.
            Query::List {
                prefix,
                start_after,
                max,
            } => self.page(prefix, start_after.as_deref(), *max),
            // The registers do not hold the feed; the replica answers it.
            Query::Changes { .. } => Reply::Refused("the feed is the replica's"),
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
            .take_while(|(k, _)| k.starts_with(prefix));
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

#[cfg(test)]
mod tests;
