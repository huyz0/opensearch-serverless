//! Peer-first copies (docs/specs/ebs-peer-reads) on a node that keeps local
//! copies: its copier asks the peers [`FleetPeers`] names before S3, each
//! over the signed transport with a short deadline. Whether it asks at all
//! is `serverless.copies.peer_reads`, read each batch.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_types::settings::Live;
use oss_writer::bulk::Owner;

use crate::boot::config::NodeConfig;
use crate::boot::support::Held;
use crate::peer_blob::{PeerBlobStore, TimedPeer};
use crate::peer_source::{FleetPeers, PEER_DEADLINE, ShardFacts};
use crate::warm_join::TransportPeer;

/// Installs the peer source on the node's local copies, when it keeps any.
pub(super) fn install(
    assembled: &crate::assemble::Assembled,
    config: &NodeConfig,
    (membership, clock): (&Arc<Membership>, &Arc<dyn LeaseClock>),
    (client, auth, live): (&Arc<Client>, &Arc<Authenticator>, Arc<Live>),
) {
    let Some(copies) = assembled.search.local_copies() else {
        return;
    };
    let role = Arc::clone(&assembled.role);
    let node_id = config.node_id.clone();
    let facts = move |index: &str, shard: u32| {
        let (min_copies, owner) = role.shard_copies(index, shard)?;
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
    let connect = move |id: &str| {
        let peer = TransportPeer::new(Arc::clone(&client), Arc::clone(&auth), leases.clone(), id);
        // ALLOC: one store a peer asked a batch, a few a batch.
        Arc::new(PeerBlobStore::new(Arc::new(TimedPeer::new(
            peer,
            PEER_DEADLINE,
        )))) as Arc<dyn BlobStore>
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
