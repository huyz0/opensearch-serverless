//! Peer reads (docs/specs/ebs-peer-reads) on a node that keeps local
//! copies: it answers other nodes' reads of its held extents on a lane of
//! its own, and its copier, and a search's read missing its copies, ask the
//! peers [`FleetPeers`] names before S3, each over the signed transport
//! with a short deadline. Whether they ask at all is
//! `serverless.copies.peer_reads`, read each batch and each miss.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};
use oss_format::NodeLease;
use oss_transport::actions::blob::COPY_READ_LANE_HEADER;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_types::settings::Live;
use oss_writer::bulk::Owner;

use crate::boot::config::NodeConfig;
use crate::boot::support::Held;
use crate::boot::transport::Slot;
use crate::peer_blob::{PeerBlobStore, TimedPeer};
use crate::peer_source::{FleetPeers, PeerUse, ShardFacts};
use crate::warm_join::TransportPeer;

/// Serves peer reads from the node's local copies through `serve`, and
/// installs the peer source on them, when it keeps any.
pub(super) fn install(
    assembled: &crate::assemble::Assembled,
    (config, serve): (&NodeConfig, Option<&Arc<Slot>>),
    (membership, clock): (&Arc<Membership>, &Arc<dyn LeaseClock>),
    (client, auth, live): (&Arc<Client>, &Arc<Authenticator>, Arc<Live>),
) {
    let Some(copies) = assembled.search.local_copies() else {
        return;
    };
    // A snapshot take of an `ebs` index reads its blobs through the same dial.
    assembled
        .snapshot_peers
        .set(Arc::clone(copies) as Arc<dyn oss_meta::PeerRanges>);
    install_on(
        (copies, &assembled.role, &assembled.budget),
        (config, serve),
        (membership, clock),
        (client, auth, live),
    );
}

/// As [`install`], over `copies`, the node's writer `role`, and the
/// `budget` its served reads reserve from.
pub(crate) fn install_on(
    (copies, role, budget): (
        &Arc<crate::local_copy::LocalCopies>,
        &Arc<crate::writer::WriterRole>,
        &oss_mem::MemoryBudget,
    ),
    (config, serve): (&NodeConfig, Option<&Arc<Slot>>),
    (membership, clock): (&Arc<Membership>, &Arc<dyn LeaseClock>),
    (client, auth, live): (&Arc<Client>, &Arc<Authenticator>, Arc<Live>),
) {
    if let Some(serve) = serve {
        serve.set(Arc::new(copies.serving(budget.clone()))).ok();
    }
    copies.set_hold_dial(hold_dial(
        &config.node_id,
        (Arc::clone(client), Arc::clone(auth)),
        (membership, Arc::clone(clock)),
    ));
    let role = Arc::clone(role);
    let node_id = config.node_id.clone();
    let opened = Arc::clone(copies);
    let facts = move |index: &str, shard: u32| {
        // What this node's last open of the shard learned: on node disks,
        // and the commit's writer, known without the index cache.
        // ALLOC: one shard name a lookup, short.
        let open = opened.on_disks(&format!("{index}/{shard}"));
        let mut facts = ShardFacts {
            on_disks: open.is_some(),
            ..ShardFacts::default()
        };
        if let Some(open) = open {
            facts.committed_by = open.writer.map(|w| w.to_string());
            // ALLOC: at most MAX_HOLDERS short ids a lookup.
            facts.holders = open.holders.iter().map(|h| h.to_string()).collect();
        }
        // A node that only searches may not cache the index: then the
        // cluster's count, and the commit's writer excluded as the gate
        // excludes itself.
        if let Some((min_copies, owner)) = role.shard_copies(index, shard) {
            facts.min_copies = min_copies;
            facts.writer = Some(match owner {
                Owner::Local => node_id.clone(),
                Owner::Node(id) => id,
            });
        }
        Some(facts)
    };
    let (client, auth, leases) = (
        Arc::clone(client),
        Arc::clone(auth),
        Held(Arc::clone(membership)),
    );
    let connect = move |id: &str, using: PeerUse| {
        let peer = TransportPeer::new(Arc::clone(&client), Arc::clone(&auth), leases.clone(), id);
        // ALLOC: one store a peer asked: a few a copier's batch, one a
        // search's read that missed the local copies under read_through.
        let timed = TimedPeer::new(peer, using.deadline());
        let timed = Arc::new(match using.lane() {
            Some(lane) => timed.on_lane(lane),
            None => timed,
        });
        Arc::new(PeerBlobStore::for_use(timed, using)) as Arc<dyn BlobStore>
    };
    let clock = Arc::clone(clock);
    let source = FleetPeers::new(
        &config.node_id,
        (Arc::new(Held(Arc::clone(membership))), live),
        (Box::new(facts), Box::new(connect)),
        Box::new(move || clock.now_millis()),
    );
    copies.set_peer_source(Arc::new(source));
}

/// How a holder reaches the sources an `ebs` ask names: over the signed
/// transport on the sources' copy lane, each read waiting at most
/// [`crate::local_copy::HOLD_DEADLINE`];
/// only nodes [`source_zone`] finds live.
fn hold_dial(
    node_id: &str,
    (client, auth): (Arc<Client>, Arc<Authenticator>),
    (membership, clock): (&Arc<Membership>, Arc<dyn LeaseClock>),
) -> crate::local_copy::Dial {
    use crate::push_link::Leases as _;
    let leases = Held(Arc::clone(membership));
    // ALLOC: once a node.
    let me = node_id.to_owned();
    Box::new(move |id: &str| {
        // ALLOC: the lease list is shared; a copy only when this node's own
        // lease is added, once a source an ask names (at most 8).
        let current = leases.current();
        let same = source_zone(&current, (&me, id), clock.now_millis())?;
        let peer = TransportPeer::new(Arc::clone(&client), Arc::clone(&auth), leases.clone(), id);
        // ALLOC: one peer a source an ebs ask names, at most 8 an ask.
        let timed = Arc::new(
            TimedPeer::new(peer, crate::local_copy::HOLD_DEADLINE).on_lane(COPY_READ_LANE_HEADER),
        );
        Some((timed as Arc<dyn crate::peer_blob::BlobPeer>, same))
    })
}

/// Whether source `id` shares this node's (`me`) zone, by their leases;
/// `None` for this node itself or a node with no lease live at `now`.
fn source_zone(leases: &[NodeLease], (me, id): (&str, &str), now: i64) -> Option<bool> {
    if id == me {
        return None;
    }
    let live = |node: &str| {
        leases
            .iter()
            .find(|l| l.node_id == node && !l.is_expired_at(now))
    };
    let theirs = live(id)?.zone();
    Some(theirs.is_some() && theirs == live(me).and_then(NodeLease::zone))
}

#[cfg(test)]
mod tests {
    // ARITH: test clock values are small; an overflow panics the test.
    #![allow(clippy::arithmetic_side_effects)]

    use super::*;

    const NOW: i64 = 1_000_000;

    fn lease(id: &str, zone: Option<&str>, expires: i64) -> NodeLease {
        let mut lease = NodeLease::new(id, &format!("e-{id}"), "127.0.0.1:1", expires);
        lease.set_zone(zone.map(str::to_owned));
        lease
    }

    // docs/specs/ebs-accept AC-6
    #[test]
    fn a_source_is_dialed_only_with_a_live_lease_and_never_this_node() {
        let mut revoked = lease("revoked", Some("a"), NOW + 60_000);
        revoked.revoked = true;
        let leases = [
            lease("me", Some("a"), NOW + 60_000),
            lease("near", Some("a"), NOW + 60_000),
            lease("far", Some("b"), NOW + 60_000),
            lease("unzoned", None, NOW + 60_000),
            lease("expired", Some("a"), NOW),
            revoked,
        ];
        let zone = |id| source_zone(&leases, ("me", id), NOW);
        assert_eq!(zone("me"), None, "never this node");
        assert_eq!(zone("near"), Some(true));
        assert_eq!(zone("far"), Some(false));
        assert_eq!(zone("unzoned"), Some(false));
        assert_eq!(zone("expired"), None, "an expired lease is not live");
        assert_eq!(zone("revoked"), None);
        assert_eq!(zone("unknown"), None);
        // A node that knows no zone of its own is in no source's zone.
        assert_eq!(source_zone(&leases, ("nobody", "near"), NOW), Some(false));
    }
}
