//! [`StoreHealth`]: the health source over the stores.

use std::collections::HashMap;
use std::sync::Arc;

use oss_cluster::heads::ShardHeadStore;
use oss_cluster::{LeaseClock, LivenessOracle, Membership};
use oss_coordinator::cluster::health::{HeadRead, IndexInput};
use oss_meta::DescriptorStore;

use super::ebs::{self, IndexEbs};
use super::{HealthSource, LiveMembers, short};

/// The most bytes a descriptor read holds.
const DESCRIPTOR_BUFFER: usize = 1 << 20;

/// A [`HealthSource`] over the stores: the node count from the membership's
/// last refresh (no request), each index from its descriptor and one head
/// read a shard.
pub struct StoreHealth {
    membership: Arc<Membership>,
    oracle: Arc<LivenessOracle>,
    heads: ShardHeadStore,
    descriptors: DescriptorStore,
    clock: Arc<dyn LeaseClock>,
}

impl StoreHealth {
    /// A source over these stores, telling the time by `clock`.
    pub fn new(
        membership: Arc<Membership>,
        oracle: Arc<LivenessOracle>,
        heads: ShardHeadStore,
        descriptors: DescriptorStore,
        clock: Arc<dyn LeaseClock>,
    ) -> Self {
        Self {
            membership,
            oracle,
            heads,
            descriptors,
            clock,
        }
    }
}

impl HealthSource for StoreHealth {
    fn nodes(&self) -> Option<usize> {
        let now = self.clock.now_millis();
        Some(self.membership.live_count_at(now))
    }

    fn members(&self) -> Option<Vec<oss_format::NodeLease>> {
        let now = self.clock.now_millis();
        Some(
            self.membership
                .current()
                .iter()
                .filter(|lease| !lease.is_expired_at(now))
                .cloned()
                // ALLOC: one lease a live node, bounded by the cluster's nodes.
                .collect(),
        )
    }

    fn visit_members(&self, read: &mut dyn FnMut(LiveMembers<'_>)) -> bool {
        let now = self.clock.now_millis();
        self.membership.with_current(|observed, local| {
            read(LiveMembers {
                observed: &observed,
                local,
                now: Some(now),
            });
        });
        true
    }

    fn index(&self, name: &str) -> IndexInput {
        self.index_short(name).0
    }

    fn short_total(&self) -> usize {
        short::total(&self.short_writers())
    }

    fn index_short(&self, name: &str) -> (IndexInput, usize) {
        let (input, short, _) = self.index_ebs(name);
        (input, short)
    }

    fn index_ebs(&self, name: &str) -> (IndexInput, usize, IndexEbs) {
        // ALLOC: one descriptor buffer an index asked about.
        let mut buf = vec![0u8; DESCRIPTOR_BUFFER];
        let (shards, uuid, on_disks) = match self.descriptors.get(name, &mut buf) {
            Ok(Some(record)) => (
                oss_cluster::routing::IndexRouting::live_of(
                    record.number_of_shards,
                    record.unit_layout,
                ),
                // ALLOC: the index's uuid, once an index asked about.
                record.uuid.to_string(),
                oss_format::EngineCaps::of(&record).local_copies,
            ),
            Ok(None) => return (IndexInput::Missing, 0, IndexEbs::default()),
            Err(_) => return (IndexInput::Unreadable, 0, IndexEbs::default()),
        };
        let ebs = ebs::leases(self);
        let mut owner_degraded = false;
        let writers = self.short_writers();
        // ALLOC: one count a short writer, a few at most.
        let mut owned = vec![0usize; writers.len()];
        let mut live = 0usize;
        let now = self.clock.now_millis();
        // Whether each owner whose stamp lapsed is alive, asked once an owner:
        // an index whose thousand shards one node holds costs one lease
        // read, not a thousand.
        // ALLOC: one entry an owner of the index.
        let mut alive: HashMap<String, bool> = HashMap::new();
        // ALLOC: one entry a shard of an index asked about.
        let reads = shards
            .into_iter()
            .map(|shard| {
                let head = self.heads.read(name, shard);
                live = live.saturating_add(1);
                if let Ok(Some(h)) = &head
                    && let Some(node) = h.owner_node_id.as_deref()
                {
                    short::note_owner(&writers, &mut owned, node, h.owner_ephemeral_id.as_deref());
                    owner_degraded |= ebs.degraded_owner(node, h.owner_ephemeral_id.as_deref());
                }
                let read = match head {
                    Err(_) => HeadRead::Unreadable,
                    Ok(None) => HeadRead::Unowned,
                    Ok(Some(head)) => match head.owner_node_id.as_deref() {
                        None => HeadRead::Unowned,
                        Some(owner) => HeadRead::Owned {
                            held: head.is_held_at(now)
                                || *alive
                                    .entry(format!(
                                        "{owner}/{}",
                                        head.owner_ephemeral_id.as_deref().unwrap_or("")
                                    ))
                                    .or_insert_with(|| {
                                        self.oracle
                                            .is_live(owner, head.owner_ephemeral_id.as_deref())
                                    }),
                        },
                    },
                };
                (shard, read)
            })
            .collect();
        let short = short::of_index(&writers, &uuid, &owned, live);
        let status = ebs.index(&uuid, on_disks, owner_degraded);
        (
            IndexInput::Shards(reads),
            short,
            IndexEbs { on_disks, status },
        )
    }
}

impl StoreHealth {
    /// The live writers whose leases name shards short, from the leases the
    /// membership holds (no request).
    fn short_writers(&self) -> Vec<short::ShortWriter> {
        let now = self.clock.now_millis();
        let mut found = Vec::new();
        self.membership.with_current(|observed, local| {
            let live = LiveMembers {
                observed: &observed,
                local,
                now: Some(now),
            };
            found = short::writers(live.iter());
        });
        found
    }
}
