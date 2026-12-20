//! Who a node copying a shard's extents asks before S3
//! (docs/specs/ebs-peer-reads): the nodes the shard's writer gate asks to
//! hold its copies, then the next few of the same ranking, in this node's
//! own zone only (every zone for a shard on node disks, below), while `serverless.copies.peer_reads` is `copies` or
//! `read_through`. The same candidates serve a search's read that misses
//! the local copies (docs/specs/ebs-holder-routing), asked only under
//! `read_through` and counted as a shadow otherwise. A shard on node disks
//! (docs/specs/ebs-accept EA-iv) asks holders in every zone, same zone
//! first, and its writer, and always reads through.
//!
//! Everything is read from what the node holds: its leases, the cluster
//! register, the index cache and what its opens learned. Finding the peers makes no request.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
use oss_cluster::copies::{CopyRule, WriterCopy, peer_candidates};
use oss_cluster::placement::ShardKey;
use oss_cluster::zones;
use oss_types::settings::{Live, Source};

use crate::copies_setting::PEER_READS;
use crate::copy_gate::{GateConfig, Mode, Shape};
use crate::local_copy::{MAX_READ_THROUGH, NoPeer, Peer, PeerSource, READ_DEADLINE, ReadPeers};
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
    /// Whether the shard keeps its segments on node disks: its reads go
    /// to holders in every zone, never the object store
    /// (docs/specs/ebs-accept EA-iv).
    pub on_disks: bool,
    /// The node that published the commit this node opened last, from its
    /// manifest: it keeps every file the commit names.
    pub committed_by: Option<String>,
    /// The holders that commit's copy gate confirmed (ADR 0907).
    pub holders: Vec<String>,
}

/// Looks up a shard's facts by index name and shard number.
pub type Facts = Box<dyn Fn(&str, u32) -> Option<ShardFacts> + Send + Sync>;

pub use crate::peer_blob::PeerUse;

impl PeerUse {
    /// How long one call waits: [`PEER_DEADLINE`] for the copier,
    /// [`READ_DEADLINE`] for a search's read, and for a read of a shard on
    /// node disks the allowance of a whole call (each call waits its own
    /// length's).
    #[must_use]
    pub const fn deadline(self) -> Duration {
        match self {
            Self::Copy | Self::OnDisksCopy => PEER_DEADLINE,
            Self::Read => READ_DEADLINE,
            Self::OnDisks => crate::peer_blob::call_allowance(MAX_READ_THROUGH),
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
    /// Whether shard `shard` (`index/n`) is on node disks, by its facts.
    fn on_disks(&self, shard: &str) -> bool {
        shard
            .rsplit_once('/')
            .and_then(|(index, n)| Some((index, n.parse::<u32>().ok()?)))
            .and_then(|(index, n)| (self.facts)(index, n))
            .is_some_and(|facts| facts.on_disks)
    }

    /// The candidates for shard `shard` (`index/n`) under the register
    /// `source`, best first, never empty: in this node's zone, or for a
    /// shard on node disks in every zone ([`on_disks_order`]); and whether
    /// it is on node disks.
    fn candidates(&self, source: &dyn Source, shard: &str) -> Result<(Vec<String>, bool), NoPeer> {
        let (index, number) = shard.rsplit_once('/').ok_or(NoPeer::Unknown)?;
        let number = number.parse::<u32>().map_err(|_| NoPeer::Unknown)?;
        let facts = (self.facts)(index, number).ok_or(NoPeer::Unknown)?;
        let leases = self.leases.current();
        let own = zones::zone_of(&leases, &self.node_id);
        // The gate excludes the writer it runs on: the shard's writer when
        // known, else the commit's.
        let writer = facts
            .writer
            .as_deref()
            .or(facts.committed_by.as_deref())
            .map_or(WriterCopy::Absent, WriterCopy::Node);
        let key = ShardKey::new(index, i32::try_from(number).unwrap_or(i32::MAX));
        let rule = rule(source, facts.min_copies);
        let now = (self.clock)();
        let candidates = peer_candidates(key, rule, writer, (&leases, &self.node_id), now);
        let same = |id: &str| own.is_some() && zones::same(own, zones::zone_of(&leases, id));
        if facts.on_disks {
            let live = |id: &str| {
                leases
                    .iter()
                    .any(|l| l.node_id == id && !l.revoked && !l.is_expired_at(now))
            };
            let writers = [facts.writer.as_deref(), facts.committed_by.as_deref()];
            // The confirmed holders that are live, then the ranking.
            let named = facts
                .holders
                .iter()
                .map(String::as_str)
                .filter(|id| live(id));
            // ALLOC: at most MAX_HOLDERS and the ranking's few ids.
            let known: Vec<&str> = named.chain(candidates.iter().copied()).collect();
            let ids = on_disks_order(&known, writers, (&self.node_id, &same, &live));
            return if ids.is_empty() {
                Err(NoPeer::Unknown)
            } else {
                Ok((ids, true))
            };
        }
        // Zoneless: a peer read could cross zones unseen.
        own.ok_or(NoPeer::NoZone)?;
        if candidates.is_empty() {
            return Err(NoPeer::Unknown);
        }
        let ids: Vec<String> = candidates
            .into_iter()
            .filter(|id| same(id))
            // ALLOC: one id a candidate, at most a few a lookup.
            .map(str::to_owned)
            .collect();
        if ids.is_empty() {
            return Err(NoPeer::OtherZone);
        }
        Ok((ids, false))
    }
}

/// A test of a node id.
type Test<'a> = &'a dyn Fn(&str) -> bool;

/// The order a shard on node disks asks its candidates in: the
/// `candidates` (the commit's confirmed holders, then the ranking) in this
/// node's zone (`same`), then the shard's `writers` that are `live` (the
/// current one, then the commit's), then the candidates in other zones. Never `me`, never one twice.
fn on_disks_order(
    candidates: &[&str],
    writers: [Option<&str>; 2],
    (me, same, live): (&str, Test<'_>, Test<'_>),
) -> Vec<String> {
    let near = candidates.iter().copied().filter(|id| same(id));
    let writers = writers.into_iter().flatten().filter(|id| live(id));
    let far = candidates.iter().copied().filter(|id| !same(id));
    // ALLOC: one id a candidate, at most the ranking's few and two writers.
    let mut ids: Vec<String> = Vec::new();
    for id in near.chain(writers).chain(far) {
        if id != me && !ids.iter().any(|known| known == id) {
            ids.push(id.to_owned());
        }
    }
    ids
}

impl PeerSource for FleetPeers {
    fn peers(&self, shard: &str) -> Result<Vec<Peer>, NoPeer> {
        let source = self.live.current();
        let on = matches!(
            PEER_READS.get(&*source).ok(),
            Some("copies" | "read_through")
        );
        // A shard on node disks has no other source: its copier asks peers
        // whatever the setting says, on the holders' copy lane. Off, no
        // other shard is ranked.
        if !on && !self.on_disks(shard) {
            return Err(NoPeer::Off);
        }
        let (ids, on_disks) = self.candidates(&*source, shard)?;
        let using = if on_disks {
            PeerUse::OnDisksCopy
        } else {
            PeerUse::Copy
        };
        Ok(ids
            .into_iter()
            .map(|id| {
                let store = (self.connect)(&id, using);
                Peer { id, store }
            })
            .collect())
    }

    fn read_peers(&self, shard: &str) -> Result<ReadPeers, NoPeer> {
        let source = self.live.current();
        let (ids, on_disks) = self.candidates(&*source, shard)?;
        // A shard on node disks has no other source: it always reads
        // through, whatever the setting says.
        let on = on_disks || PEER_READS.get(&*source).ok() == Some("read_through");
        Ok(ReadPeers { on, ids })
    }

    fn read_store(&self, id: &str) -> Option<Arc<dyn BlobStore>> {
        Some((self.connect)(id, PeerUse::Read))
    }

    fn on_disks_store(&self, id: &str) -> Option<Arc<dyn BlobStore>> {
        Some((self.connect)(id, PeerUse::OnDisks))
    }
}

#[cfg(test)]
#[path = "peer_source_tests.rs"]
mod tests;
