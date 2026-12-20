//! The keys a group was written at lately, for a split by write rate: a
//! bounded ring kept by each replica as it applies, outside the replicated
//! state (a snapshot does not carry it, and nothing decides on it but where
//! a leader cuts a hot range).

use std::collections::VecDeque;

/// How many written keys are kept.
pub const RECENT_KEYS: usize = 128;

/// The fewest written keys a cut is chosen from.
pub const MIN_RECENT: usize = 16;

/// The most bytes of a written key kept: a prefix sorts at or before its
/// key, so it is still a cut, and the ring stays a few KiB a group.
pub const KEPT_KEY_BYTES: usize = 64;

/// The keys written lately, oldest first.
#[derive(Debug, Default, Clone)]
pub(super) struct Recent {
    keys: VecDeque<String>,
}

impl Recent {
    /// Notes a write at `key`, forgetting the oldest past [`RECENT_KEYS`].
    pub(super) fn note(&mut self, key: &str) {
        if self.keys.len() >= RECENT_KEYS {
            self.keys.pop_front();
        }
        let mut end = key.len().min(KEPT_KEY_BYTES);
        while !key.is_char_boundary(end) {
            end = end.saturating_sub(1);
        }
        // ALLOC: one key prefix a write, KEPT_KEY_BYTES at most, RECENT_KEYS kept.
        self.keys
            .push_back(key.get(..end).unwrap_or_default().to_owned());
    }

    /// Where a range written at these keys is cut so the writes fall about
    /// half on each side: the median key, when at least a quarter of the
    /// writes fall on each side of it. `None` below [`MIN_RECENT`] writes,
    /// or when one key (or a few) takes so many writes that no cut leaves a
    /// quarter on each side: such a range would only shed cold keys.
    pub(super) fn point(&self) -> Option<String> {
        if self.keys.len() < MIN_RECENT {
            return None;
        }
        // ALLOC: one reference a kept key, at most RECENT_KEYS.
        let mut sorted: Vec<&str> = self.keys.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        let at = *sorted.get(sorted.len() / 2)?;
        let below = sorted.partition_point(|k| *k < at);
        let quarter = sorted.len() / 4;
        if below < quarter || sorted.len().saturating_sub(below) < quarter {
            return None;
        }
        // ALLOC: the cut key.
        Some(at.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(keys: &[&str]) -> Recent {
        let mut r = Recent::default();
        for k in keys {
            r.note(k);
        }
        r
    }

    #[test]
    fn the_cut_is_the_median_written_key() {
        let keys: Vec<String> = (0..20).map(|i| format!("k{i:02}")).collect();
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        assert_eq!(written(&refs).point().as_deref(), Some("k10"));
    }

    #[test]
    fn too_few_writes_or_a_lopsided_load_give_no_cut() {
        assert_eq!(written(&["a"; 15]).point(), None);
        assert_eq!(written(&["a"; 40]).point(), None);
        // A hot key and a few cold ones: no side would hold a quarter.
        let mut keys = vec!["m"; 30];
        keys.extend(["a", "z"]);
        assert_eq!(written(&keys).point(), None);
        let mut low = vec!["a"; 30];
        low.push("q");
        assert_eq!(written(&low).point(), None);
        // Two hot keys share the load: cut between them.
        let mut two = vec!["b"; 16];
        two.extend(["p"; 16]);
        assert_eq!(written(&two).point().as_deref(), Some("p"));
    }

    #[test]
    fn a_long_key_is_kept_as_a_prefix_that_still_cuts() {
        let long = "x".repeat(300);
        let mut r = Recent::default();
        r.note(&long);
        assert_eq!(r.keys.front().map(String::len), Some(KEPT_KEY_BYTES));
        let mut keys: Vec<String> = (0..20).map(|i| format!("{i:02}{long}")).collect();
        keys.sort();
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let at = written(&refs).point().expect("a cut");
        assert!(at.len() <= KEPT_KEY_BYTES && at.as_str() <= keys[10].as_str());
        assert!(at.as_str() > keys[9].as_str());
    }

    #[test]
    fn only_the_latest_writes_are_kept() {
        let mut r = Recent::default();
        for i in 0..RECENT_KEYS {
            r.note(&format!("old{i:03}"));
        }
        for i in 0..RECENT_KEYS {
            r.note(&format!("new{i:03}"));
        }
        assert_eq!(r.keys.len(), RECENT_KEYS);
        assert!(r.point().is_some_and(|k| k.starts_with("new")));
    }
}
