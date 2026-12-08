//! Peer reads (docs/specs/ebs-peer-reads) on a node that keeps local
//! copies: it answers other nodes' reads of its held extents on a lane of
//! its own, and its copier, and a search's read missing its copies, ask the
//! peers [`FleetPeers`] names before S3, each over the signed transport
//! with a short deadline. Whether they ask at all is
//! `serverless.copies.peer_reads`, read each batch and each miss.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};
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
    if let Some(serve) = serve {
        serve
            .set(Arc::new(copies.serving(assembled.budget.clone())))
            .ok();
    }
    let role = Arc::clone(&assembled.role);
    let node_id = config.node_id.clone();
    let facts = move |index: &str, shard: u32| {
        // A node that only searches may not cache the index: then the
        // cluster's count, and no writer excluded, which asks the gate's
        // holders and the writer too.
        let Some((min_copies, owner)) = role.shard_copies(index, shard) else {
            return Some(ShardFacts::default());
        };
        let writer = match owner {
            Owner::Local => node_id.clone(),
            Owner::Node(id) => id,
        };
        Some(ShardFacts {
            min_copies,
            writer: Some(writer),
        })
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
        let timed = Arc::new(TimedPeer::new(peer, using.deadline()));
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
