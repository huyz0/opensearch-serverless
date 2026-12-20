//! The shards this node opened that keep their segments on node disks
//! (docs/specs/ebs-accept EA-iv): learned at each open from the index's
//! descriptor and the commit's manifest, which a node that only searches
//! reads although it may never cache the index. A read of such a shard
//! goes to holders, never the object store; the commit's writer is one of
//! them.
//!
//! Bounded: past [`MAX_OPENED`] shards the one opened longest ago is
//! forgotten, and its next open notes it again; finding it scans the map
//! under its lock, once an open of a shard not noted yet while full.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::local_copy::LocalCopies;

/// The most shards remembered.
pub const MAX_OPENED: usize = 16_384;

/// What an open learned of a shard on node disks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedOnDisks {
    /// The index's uuid, which every segment blob's key names: a read
    /// checks its key against it, so an index recreated under the name is
    /// never taken for this one.
    pub uuid: Arc<str>,
    /// The node that published the opened commit, when its manifest names
    /// one: it keeps every file the commit names.
    pub writer: Option<Arc<str>>,
    /// The holders the commit's copy gate confirmed, from its manifest
    /// (ADR 0907): at most `oss_format::MAX_HOLDERS`.
    pub holders: Box<[Arc<str>]>,
}

/// The shards on node disks this node opened, by `index/shard`.
#[derive(Default)]
pub(in crate::local_copy) struct OnDisks {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// Each shard's facts and the stamp of its last open.
    shards: HashMap<Box<str>, (OpenedOnDisks, u64)>,
    stamp: u64,
}

impl OnDisks {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes an open of `shard`: on node disks with `facts`, or not
    /// (`None`), which forgets it (an index of that name recreated in the
    /// object store).
    fn note(&self, shard: &str, facts: Option<OpenedOnDisks>) {
        let mut inner = self.lock();
        let Some(facts) = facts else {
            inner.shards.remove(shard);
            return;
        };
        inner.stamp = inner.stamp.saturating_add(1);
        let stamp = inner.stamp;
        if let Some(entry) = inner.shards.get_mut(shard) {
            *entry = (facts, stamp);
            return;
        }
        if inner.shards.len() >= MAX_OPENED {
            let oldest = inner
                .shards
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(name, _)| name.clone());
            if let Some(oldest) = oldest {
                inner.shards.remove(&oldest);
            }
        }
        // ALLOC: one entry a shard opened on node disks, at most MAX_OPENED.
        inner.shards.insert(shard.into(), (facts, stamp));
    }

    /// What the last open of `shard` learned, when it is on node disks.
    pub(in crate::local_copy) fn get(&self, shard: &str) -> Option<OpenedOnDisks> {
        self.lock()
            .shards
            .get(shard)
            .map(|(facts, _)| facts.clone())
    }

    /// How many shards are remembered.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().shards.len()
    }
}

impl LocalCopies {
    /// Notes an open of shard `shard` (`index/n`): on node disks with
    /// `facts`, or not (`None`).
    pub fn opened_on_disks(&self, shard: &str, facts: Option<OpenedOnDisks>) {
        self.shared.peers.on_disks.note(shard, facts);
    }

    /// What the last open of shard `shard` (`index/n`) learned, when the
    /// shard is on node disks.
    #[must_use]
    pub fn on_disks(&self, shard: &str) -> Option<OpenedOnDisks> {
        self.shared.peers.on_disks.get(shard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(uuid: &str, writer: &str) -> OpenedOnDisks {
        OpenedOnDisks {
            uuid: uuid.into(),
            writer: Some(writer.into()),
            holders: Box::default(),
        }
    }

    // docs/specs/ebs-accept AC-7
    #[test]
    fn an_open_notes_the_shard_a_later_open_replaces_it_and_one_off_disks_forgets_it() {
        let on = OnDisks::default();
        assert_eq!(on.get("i/0"), None);
        on.note("i/0", Some(facts("u1", "w1")));
        assert_eq!(on.get("i/0"), Some(facts("u1", "w1")));
        on.note("i/0", Some(facts("u1", "w2")));
        assert_eq!(
            on.get("i/0"),
            Some(facts("u1", "w2")),
            "the newest commit's writer"
        );
        on.note("i/0", None);
        assert_eq!(on.get("i/0"), None, "recreated in the object store");
        assert_eq!(on.len(), 0);
    }

    // docs/specs/ebs-accept AC-7
    #[test]
    fn past_the_bound_the_shard_opened_longest_ago_is_forgotten() {
        let on = OnDisks::default();
        for n in 0..MAX_OPENED {
            on.note(&format!("i/{n}"), Some(facts("u", "w")));
        }
        // Opened again: now the newest.
        on.note("i/0", Some(facts("u", "w")));
        on.note("j/0", Some(facts("u", "w")));
        assert_eq!(on.len(), MAX_OPENED);
        assert!(on.get("i/0").is_some(), "opened again lately");
        assert!(on.get("i/1").is_none(), "opened longest ago");
        assert!(on.get("j/0").is_some());
    }
}
