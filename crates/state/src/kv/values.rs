//! A page of registers with their values, for a reader that would
//! otherwise list the keys and then read them one by one.

use std::ops::Bound;

use oss_blob::store::MAX_LIST_KEYS;

use super::Kv;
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
            entries.push((key.clone(), *generation, value.clone()));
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
