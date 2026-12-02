//! Where placement puts the held shards being written: hashed over the
//! writers once, then, after a join, over the joiners alone.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use oss_cluster::placement::{ShardKey, owner_weighted, owner_with_added};
use oss_format::NodeLease;

use super::Misplaced;
use crate::writer::slot::ShardSlot;
use crate::writer::{Key, WriterRole, lock, now_millis};

/// The writers the last placement saw, sorted, and each active held
/// shard's owner then with its rendezvous weight.
#[derive(Default)]
pub(super) struct Placed {
    ids: Vec<String>,
    owners: HashMap<Key, (String, i32)>,
}

impl WriterRole {
    /// The held shards written lately, not pinned, whose placement owner
    /// over `writers` is another node. A shard placed last time, whose owner
    /// is still a writer, is placed again over the writers that joined
    /// since alone (rendezvous moves a key only to a joiner); the rest over
    /// every writer. `placed` keeps each active shard's owner and weight for
    /// the next time, so a join hashes each shard over its joiners, not the
    /// fleet.
    pub(super) fn misplaced(
        &self,
        writers: &[&NodeLease],
        local: &str,
        placed: &mut Placed,
    ) -> Vec<Misplaced> {
        let now = now_millis();
        let active_millis = self.hand_back.active_millis.load(Ordering::Relaxed);
        // ALLOC: one id a writer, at most the fleet, once a placement.
        let mut ids: Vec<&str> = writers.iter().map(|l| l.node_id.as_str()).collect();
        // Sorted for the lookups below only; rank ties are broken inside
        // placement, in Java's order.
        ids.sort_unstable();
        // ALLOC: the writers that joined since, at most the fleet.
        let added: Vec<&str> = ids
            .iter()
            .copied()
            .filter(|id| placed.ids.binary_search_by(|p| p.as_str().cmp(id)).is_err())
            .collect();
        // The handles first, so no slot lock (held across a whole write on
        // the depth-1 path) is waited on under the node-wide map lock.
        // ALLOC: one handle a held shard, once a placement.
        let slots: Vec<(Key, Arc<Mutex<ShardSlot>>)> = lock(&self.shards)
            .iter()
            .map(|(k, slot)| (k.clone(), Arc::clone(slot)))
            .collect();
        let before = std::mem::take(&mut placed.owners);
        let mut misplaced = Vec::new();
        for (key, slot) in slots {
            let active = {
                let s = lock(&slot);
                !s.asleep() && now.saturating_sub(s.used_at()) <= active_millis
            };
            if !active || self.pinned(&key.0) {
                continue;
            }
            let Some(name) = self.names.name_of(&key.0) else {
                continue;
            };
            let shard = ShardKey::new(&name, i32::try_from(key.1).unwrap_or(i32::MAX));
            let kept = before
                .get(&key)
                .filter(|(id, _)| ids.binary_search(&id.as_str()).is_ok());
            let best = match kept {
                Some((id, weight)) => {
                    let (to, w) =
                        owner_with_added(shard, (id.as_str(), *weight), added.iter().copied());
                    (to.to_owned(), w)
                }
                None => match owner_weighted(shard, ids.iter().copied()) {
                    // ALLOC: one id a shard placed.
                    Some((to, w)) => (to.to_owned(), w),
                    None => continue,
                },
            };
            if best.0 != local {
                // ALLOC: one name and id a misplaced shard.
                misplaced.push(Misplaced {
                    key: key.clone(),
                    name: name.to_string(),
                    to: best.0.clone(),
                    failures: 0,
                    retry_at: i64::MIN,
                });
            }
            // ALLOC: one entry an active held shard, bounded by the held shards.
            placed.owners.insert(key, best);
        }
        // ALLOC: one id a writer, at most the fleet.
        placed.ids = ids.into_iter().map(str::to_owned).collect();
        misplaced
    }
}
