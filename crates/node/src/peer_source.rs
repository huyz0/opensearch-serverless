//! Who a node copying a shard's extents asks before S3
//! (docs/specs/ebs-peer-reads): the nodes the shard's writer gate asks to
//! hold its copies, then the next few of the same ranking, in this node's
//! own zone only, while `serverless.copies.peer_reads` is `copies` or
//! `read_through`. The same candidates serve a search's read that misses
//! the local copies (docs/specs/ebs-holder-routing), asked only under
//! `read_through` and counted as a shadow otherwise.
//!
//! Everything is read from what the node holds: its leases, the cluster
//! register and the index cache. Finding the peers makes no request.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
use oss_cluster::copies::{CopyRule, WriterCopy, peer_candidates};
use oss_cluster::placement::ShardKey;
use oss_cluster::zones;
use oss_types::settings::{Live, Source};

use crate::copies_setting::PEER_READS;
use crate::copy_gate::{GateConfig, Mode, Shape};
use crate::local_copy::{NoPeer, Peer, PeerSource, READ_DEADLINE, ReadPeers};
use crate::push_link::Leases;

/// How long one peer call of a copy waits: a quick answer or S3.
pub const PEER_DEADLINE: Duration = Duration::from_millis(300);

/// What the node knows of one shard with no request: its index's own copy
/// count, and its writer's node id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShardFacts {
    /// `index.serverless.copies.min`, when the index sets it.
    pub min_copies: Option<usize>,
    /// The node that writes the shard, when known.
    pub writer: Option<String>,
}

/// Looks up a shard's facts by index name and shard number.
pub type Facts = Box<dyn Fn(&str, u32) -> Option<ShardFacts> + Send + Sync>;

pub use crate::peer_blob::PeerUse;

impl PeerUse {
    /// How long one call waits: [`PEER_DEADLINE`] for the copier,
    /// [`READ_DEADLINE`] for a search's read.
    #[must_use]
    pub const fn deadline(self) -> Duration {
        match self {
            Self::Copy => PEER_DEADLINE,
            Self::Read => READ_DEADLINE,
        }
    }
}

/// A store over one peer's local copies, by node id, for a use.
pub type Connect = Box<dyn Fn(&str, PeerUse) -> Arc<dyn BlobStore> + Send + Sync>;

/// The peers of a node's fleet, as its leases, register and index cache
/// show them.
pub struct FleetPeers {
    node_id: String,
    leases: Arc<dyn Leases>,
    live: Arc<Live>,
    facts: Facts,
    connect: Connect,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl FleetPeers {
    /// The peers node `node_id` asks, over `leases`, following `live` (the
    /// cluster register), learning each shard from `facts` and reaching a
    /// peer through `connect`, at `clock` (milliseconds as leases count).
    #[must_use]
    pub fn new(
        node_id: &str,
        (leases, live): (Arc<dyn Leases>, Arc<Live>),
        (facts, connect): (Facts, Connect),
        clock: Box<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        Self {
            // ALLOC: once a node.
            node_id: node_id.to_owned(),
            leases,
            live,
            facts,
            connect,
            clock,
        }
    }
}

/// The rule the writer's gate takes for an index whose own count is
/// `index`, as `source` names the cluster's.
fn rule(source: &dyn Source, index: Option<usize>) -> CopyRule {
    let start = GateConfig {
        mode: Mode::Off,
        rule: CopyRule::default(),
        deadline: Duration::ZERO,
        rate: 0,
        spare: 0,
    };
    let cluster = start.followed(source).rule;
    Shape::read(source).rule(cluster, index)
}

impl FleetPeers {
    /// The same-zone candidates for shard `shard` (`index/n`) under the
    /// register `source`, best first, never empty.
    fn candidates(&self, source: &dyn Source, shard: &str) -> Result<Vec<String>, NoPeer> {
        let (index, number) = shard.rsplit_once('/').ok_or(NoPeer::Unknown)?;
        let number = number.parse::<u32>().map_err(|_| NoPeer::Unknown)?;
        let facts = (self.facts)(index, number).ok_or(NoPeer::Unknown)?;
        let leases = self.leases.current();
        // Zoneless: a peer read could cross zones unseen.
        let own = zones::zone_of(&leases, &self.node_id).ok_or(NoPeer::NoZone)?;
        let writer = facts
            .writer
            .as_deref()
            .map_or(WriterCopy::Absent, WriterCopy::Node);
        let key = ShardKey::new(index, i32::try_from(number).unwrap_or(i32::MAX));
        let rule = rule(source, facts.min_copies);
        let candidates =
            peer_candidates(key, rule, writer, (&leases, &self.node_id), (self.clock)());
        if candidates.is_empty() {
            return Err(NoPeer::Unknown);
        }
        let ids: Vec<String> = candidates
            .into_iter()
            .filter(|id| zones::same(Some(own), zones::zone_of(&leases, id)))
            // ALLOC: one id a candidate, at most a few a lookup.
            .map(str::to_owned)
            .collect();
        if ids.is_empty() {
            return Err(NoPeer::OtherZone);
        }
        Ok(ids)
    }
}

impl PeerSource for FleetPeers {
    fn peers(&self, shard: &str) -> Result<Vec<Peer>, NoPeer> {
        let source = self.live.current();
        if !matches!(
            PEER_READS.get(&*source).ok(),
            Some("copies" | "read_through")
        ) {
            return Err(NoPeer::Off);
        }
        Ok(self
            .candidates(&*source, shard)?
            .into_iter()
            .map(|id| {
                let store = (self.connect)(&id, PeerUse::Copy);
                Peer { id, store }
            })
            .collect())
    }

    fn read_peers(&self, shard: &str) -> Result<ReadPeers, NoPeer> {
        let source = self.live.current();
        let on = PEER_READS.get(&*source).ok() == Some("read_through");
        let ids = self.candidates(&*source, shard)?;
        Ok(ReadPeers { on, ids })
    }

    fn read_store(&self, id: &str) -> Option<Arc<dyn BlobStore>> {
        Some((self.connect)(id, PeerUse::Read))
    }
}

#[cfg(test)]
#[path = "peer_source_tests.rs"]
mod tests;
