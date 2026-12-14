//! What the repair walks say of the lines of indices on node disks, for
//! the node's lease (docs/specs/ebs-health D1, D2): the lines waiting for
//! copies, and the lost ones, those no holder asked had a copy of on two
//! walks in a row.

use std::collections::HashSet;

use oss_format::{EbsNamed, MAX_EBS_UUIDS};

/// One entry's lines of indices on node disks, as its walks left them.
#[derive(Debug, Default)]
pub(super) struct EbsLines {
    /// Shards (`uuid/number`) waiting for copies.
    waiting: HashSet<String>,
    /// Of those, the ones no holder asked had a copy of at this walk.
    no_copy: HashSet<String>,
    /// Of those, the ones no holder had a copy of at the walk before too.
    lost: HashSet<String>,
}

impl EbsLines {
    /// Counts the shard at `key` waiting, `no_copy` when no holder asked
    /// had a copy of it.
    pub(super) fn wait(&mut self, key: &str, no_copy: bool) {
        // ALLOC: one key a waiting line, at most the record's lines.
        self.waiting.insert(key.to_owned());
        if no_copy {
            // ALLOC: as above.
            self.no_copy.insert(key.to_owned());
        }
    }

    /// This walk's lines, named lost where the walk `before` found no copy
    /// of them either.
    pub(super) fn after(mut self, before: &Self) -> Self {
        // ALLOC: at most this walk's lines.
        self.lost = self
            .no_copy
            .iter()
            .filter(|k| before.no_copy.contains(*k))
            .cloned()
            .collect();
        self
    }
}

/// The lost and the waiting lines of every entry in `lines`, each with
/// their index uuids, or none named when more than [`MAX_EBS_UUIDS`]
/// (none named reads as every index); `None` for none.
pub(super) fn named<'a>(
    lines: impl Iterator<Item = &'a EbsLines>,
) -> (Option<EbsNamed>, Option<EbsNamed>) {
    let (mut lost, mut waiting) = (EbsNamed::default(), EbsNamed::default());
    let (mut lost_over, mut waiting_over) = (false, false);
    for entry in lines {
        add((&mut lost, &mut lost_over), &entry.lost);
        add((&mut waiting, &mut waiting_over), &entry.waiting);
    }
    let some = |n: EbsNamed| (n.count > 0).then_some(n);
    (some(lost), some(waiting))
}

/// Adds the shards `keys` to `named`: their count, and their index
/// uuids, until one past [`MAX_EBS_UUIDS`] sets `over` and names none.
fn add((named, over): (&mut EbsNamed, &mut bool), keys: &HashSet<String>) {
    let n = u32::try_from(keys.len()).unwrap_or(u32::MAX);
    named.count = named.count.saturating_add(n);
    for key in keys {
        let uuid = key.rsplit_once('/').map_or(key.as_str(), |(uuid, _)| uuid);
        if *over || named.names(uuid) {
            continue;
        }
        if named.uuids.len() >= MAX_EBS_UUIDS {
            *over = true;
            named.uuids.clear();
        } else {
            // ALLOC: one uuid, at most MAX_EBS_UUIDS.
            named.uuids.push(uuid.to_owned());
        }
    }
}

#[cfg(test)]
#[path = "lines_tests.rs"]
mod tests;
