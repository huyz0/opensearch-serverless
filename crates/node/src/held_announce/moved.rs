//! Shards held off their placement: a writer's answer can say that another
//! node holds a shard in its place (it stayed with its holder after a join,
//! or was steered or handed there). The reader then tells that node instead
//! of the one write routing names, and keeps doing so while it is a live
//! writer and does not say it knows nothing of the shard.
//!
//! A hint is followed at most [`MAX_HOPS`] times for a shard between two
//! reminders; past that, hints for it wait for the next reminder, so two
//! writers naming each other cost a few requests, not one a pass.

use std::time::Instant;

use oss_format::NodeLease;
use oss_transport::actions::held::Place;
use oss_transport::actions::tail::ShardRef;

use super::{MAX_TOLD, State, Told};

/// The most hints followed for one shard between reminders.
pub const MAX_HOPS: u8 = 3;

/// The node a hint named for a shard (none once that node said it knows
/// nothing of it), the index's uuid then, and the hints followed for it
/// since the last reminder.
pub(super) struct Moved {
    node: Option<String>,
    uuid: String,
    hops: u8,
}

impl State {
    /// The writer a hint named for shard `key` of index `uuid`, while it
    /// holds a live writer lease among `writers`; a hint whose node left is
    /// dropped, and the shard goes back to the node write routing names.
    pub(super) fn hinted(
        &mut self,
        key: &(String, i32),
        uuid: &str,
        writers: &[&NodeLease],
    ) -> Option<Told> {
        let moved = self.moved.get(key)?;
        if moved.uuid != uuid {
            // A hint for an index since made again under its name.
            self.moved.remove(key);
            return None;
        }
        let node = moved.node.as_ref()?;
        let Some(lease) = writers.iter().find(|l| l.node_id == *node) else {
            self.moved.remove(key);
            return None;
        };
        Some(Told {
            // ALLOC: one writer's ids a shard held off its placement.
            node: lease.node_id.clone(),
            ephemeral: lease.ephemeral_id.clone(),
            uuid: uuid.to_owned(),
        })
    }

    /// Takes the places the answer of node `from` carried for `shards`: a
    /// shard held by another live writer is told to it at the next pass; a
    /// shard the node a hint named knows nothing of goes back to the node
    /// write routing names, at the next pass. An answer that says nothing
    /// (a writer of an older build) changes nothing.
    pub(super) fn placed(
        &mut self,
        from: &str,
        shards: &[ShardRef],
        places: &[Place],
        now: Instant,
    ) {
        if places.len() != shards.len() {
            return;
        }
        for (shard, place) in shards.iter().zip(places) {
            // ALLOC: one key a shard an answer placed.
            let key = (shard.index_name.clone(), shard.shard);
            match place {
                Place::Held => {}
                Place::Moved(node) => {
                    let live = self.writers.iter().any(|(n, _)| n == node);
                    let hops = self.moved.get(&key).map_or(0, |m| m.hops);
                    let room = self.moved.len() < MAX_TOLD || self.moved.contains_key(&key);
                    // A hint naming this node is followed as any other: a
                    // shard this node writes is not sent.
                    if node == from || !live || hops >= MAX_HOPS || !room {
                        continue;
                    }
                    self.moved.insert(
                        key,
                        Moved {
                            // ALLOC: one id and uuid a shard held off its placement.
                            node: Some(node.clone()),
                            uuid: shard.index_uuid.clone(),
                            hops: hops.saturating_add(1),
                        },
                    );
                    self.retry_at = Some(now);
                }
                Place::Unknown => {
                    if let Some(moved) = self.moved.get_mut(&key)
                        && moved.node.as_deref() == Some(from)
                    {
                        // The hops stay counted: a routed writer that names
                        // this node again is followed only within the bound.
                        moved.node = None;
                        // Told afresh to the node write routing names.
                        self.told.remove(&key);
                        self.retry_at = Some(now);
                    }
                }
            }
        }
    }

    /// At a reminder: forgets the hints of shards no longer open, and lets
    /// each shard follow hints again.
    pub(super) fn remind_moved(&mut self, open: impl Fn(&(String, i32)) -> bool) {
        self.moved.retain(|key, moved| {
            moved.hops = 0;
            open(key)
        });
    }
}
