//! Requests counted by key, so a test can tell the reads of one object or
//! prefix from the node's other traffic (its lease and membership reads
//! land in a window at random, and a total cannot say which were whose).

use std::collections::BTreeMap;
use std::sync::Mutex;

use super::{Emulator, lock};
use crate::op::S3Op;

/// Per kind and key, how many requests named it.
#[derive(Debug, Default)]
pub(crate) struct KeyCounts {
    counts: Mutex<BTreeMap<(usize, String), u64>>,
}

impl KeyCounts {
    /// One request of kind `op` named `key`.
    pub(crate) fn record(&self, op: S3Op, key: &str) {
        let mut counts = lock(&self.counts);
        // ALLOC: one entry a key a test store holds, at most its objects.
        let entry = counts.entry((op.index(), key.to_owned())).or_insert(0); // ALLOC: as above.
        *entry = entry.saturating_add(1);
    }

    fn under(&self, op: S3Op, prefix: &str) -> u64 {
        lock(&self.counts)
            // ALLOC: the prefix, once, as the range's start.
            .range((op.index(), prefix.to_owned())..)
            .take_while(|((index, key), _)| *index == op.index() && key.starts_with(prefix))
            .fold(0u64, |sum, (_, n)| sum.saturating_add(*n))
    }
}

impl Emulator {
    /// Every key the reads (GETs, ranged GETs, HEADs) named since the store
    /// was made, with the kind and how many: for a test that wants to see
    /// where reads went. PUT, Copy, List and Delete are counted by kind only.
    #[must_use]
    pub fn read_counts(&self) -> Vec<(S3Op, String, u64)> {
        lock(&self.keys.counts)
            .iter()
            .filter_map(|((index, key), n)| {
                // ALLOC: one entry a key counted, at most the store's keys.
                S3Op::ALL.get(*index).map(|op| (*op, key.clone(), *n))
            })
            .collect() // ALLOC: as above.
    }

    /// How many requests of kind `op` named a key starting with `prefix`,
    /// since the store was made: reads only (GET, ranged GET, HEAD); any
    /// other kind is 0, counted by kind only.
    pub fn requests_under(&self, op: S3Op, prefix: &str) -> u64 {
        self.keys.under(op, prefix)
    }

    /// How many PUTs (plain, conditional and creates, refused ones included)
    /// named a key starting with `prefix`, since the store was made: for a
    /// test that leaves one kind of traffic, such as a node's lease renewals,
    /// out of a count.
    pub fn puts_under(&self, prefix: &str) -> u64 {
        self.puts.under(S3Op::Put, prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::SliceSource;
    use crate::store::{BlobStore, ByteRange};

    #[test]
    fn requests_are_counted_by_kind_and_key_prefix() {
        let store = Emulator::new(1 << 20, 1);
        let mut buf = [0u8; 64];
        for key in ["a/1", "a/2", "b/1"] {
            store
                .put(key, &mut SliceSource::new(b"x"), &mut buf)
                .expect("put");
        }
        for key in ["a/1", "a/1", "a/2", "b/1"] {
            store
                .get(key, ByteRange::Full, &mut buf, &mut |_: &[u8]| Ok(()))
                .expect("get");
        }
        store.head("a/2").expect("head");
        assert_eq!(store.requests_under(S3Op::Get, "a/"), 3);
        assert_eq!(store.requests_under(S3Op::Get, "a/1"), 2);
        assert_eq!(store.requests_under(S3Op::Get, "b/"), 1);
        assert_eq!(store.requests_under(S3Op::Get, "c/"), 0);
        assert_eq!(store.requests_under(S3Op::Head, "a/"), 1);
        assert_eq!(store.requests_under(S3Op::Head, "b/"), 0);
        assert_eq!(store.requests_under(S3Op::Get, ""), 4);
        let counts = store.read_counts();
        assert!(counts.contains(&(S3Op::Get, "a/1".to_owned(), 2)));
        assert!(counts.contains(&(S3Op::Head, "a/2".to_owned(), 1)));
        assert_eq!(counts.len(), 4, "reads only: {counts:?}");
        assert_eq!(store.puts_under("a/"), 2);
        assert_eq!(store.puts_under("b/1"), 1);
        assert_eq!(store.puts_under("c/"), 0);
        let refused = store
            .create_if_absent("a/1", &mut SliceSource::new(b"y"), &mut buf)
            .expect("create");
        assert_eq!(refused, crate::store::CreateOutcome::AlreadyExists);
        assert_eq!(store.puts_under("a/"), 3, "a refused create counts");
    }
}
