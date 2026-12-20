//! A page of registers with their values, for a reader that would
//! otherwise list the keys and then read them one by one.

use std::collections::BTreeMap;
use std::ops::Bound;

use oss_blob::store::MAX_LIST_KEYS;

use super::{Held, Kv};
use crate::command::{MAX_VALUES_PAGE_BYTES, Reply};

impl Kv {
    /// The registers with `prefix` after `start_after` that this range
    /// serves, until the keys and values taken reach `max_bytes` (clamped to
    /// [`MAX_VALUES_PAGE_BYTES`]) or the page holds [`MAX_LIST_KEYS`]; one
    /// comes whenever one is left.
    // LIST: a walk of the in-memory map; no store request.
    pub(super) fn values(&self, prefix: &str, start_after: Option<&str>, max_bytes: u64) -> Reply {
        let max_bytes = usize::try_from(max_bytes.min(MAX_VALUES_PAGE_BYTES)).unwrap_or(usize::MAX);
        let from = match start_after {
            Some(after) if after >= prefix => Bound::Excluded(after),
            _ => Bound::Included(prefix),
        };
        let mut matching = self
            .registers
            .range::<str, _>((from, Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix))
            .filter(|(k, _)| !self.range.outside(k) && !self.range.frozen(k));
        // ALLOC: at most MAX_LIST_KEYS registers and MAX_VALUES_PAGE_BYTES
        // plus one register of keys and values.
        let mut entries = Vec::new();
        let mut bytes = 0_usize;
        for (key, (generation, value)) in matching.by_ref() {
            entries.push((key.clone(), *generation, value.to_vec()));
            bytes = bytes.saturating_add(key.len()).saturating_add(value.len());
            if bytes >= max_bytes || entries.len() >= MAX_LIST_KEYS {
                break;
            }
        }
        Reply::Values {
            entries,
            truncated: matching.next().is_some(),
        }
    }
}

// A hash and a count of the registers from `at` on.
pub(super) fn summary(registers: &BTreeMap<String, Held>, at: &str) -> (u64, u64) {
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
