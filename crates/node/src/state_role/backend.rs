//! The plugins' registers on the state group (`serverless.state.backend` =
//! `group`): a client of the boot group, reached over the signed transport
//! by any node, voter or not.

use std::sync::Arc;

use oss_blob::state::StateStore;
use oss_cluster::lease::{LeaseClock, Membership};
use oss_state::NodeId;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::client::{ClientSettings, GroupClient};
use super::link::{PeerProcess, TransportLink};

/// The group every node boots: it holds the plugins' registers.
pub const BOOT_GROUP: u64 = 1;

/// A link that calls the peers `membership` holds live leases of.
#[must_use]
pub fn transport_link(
    (membership, clock): (&Arc<Membership>, &Arc<dyn LeaseClock>),
    (client, auth): (&Arc<Client>, &Arc<Authenticator>),
) -> Arc<TransportLink> {
    let (members, clock) = (Arc::clone(membership), Arc::clone(clock));
    Arc::new(TransportLink::new(
        Arc::clone(client),
        Arc::clone(auth),
        Box::new(move |node: &str| {
            let now = clock.now_millis();
            members
                .current()
                .iter()
                .find(|l| l.node_id == node && !l.revoked && l.expires_at_millis > now)
                .and_then(|l| {
                    Some(PeerProcess {
                        node_id: l.node_id.clone(),
                        ephemeral_id: l.ephemeral_id.clone(),
                        address: l.address.parse().ok()?,
                        // ALLOC: the zone's name, one lookup.
                        zone: l.zone().map(std::sync::Arc::from),
                    })
                })
        }),
    ))
}

/// The boot group as a register store, asked through `members`.
#[must_use]
pub fn group_store(
    members: Vec<(NodeId, String)>,
    link: Arc<TransportLink>,
) -> Arc<dyn StateStore> {
    // ALLOC: one client a node, at its start.
    Arc::new(GroupClient::open(
        BOOT_GROUP,
        members,
        link,
        ClientSettings::default(),
    ))
}

/// The plugins' registers on the group, when the node's settings say so.
#[must_use]
pub fn group_backend(
    group: &Option<Vec<(NodeId, String)>>,
    (membership, clock, client, auth): (
        &Arc<Membership>,
        &Arc<dyn LeaseClock>,
        &Arc<Client>,
        &Arc<Authenticator>,
    ),
) -> Option<Arc<dyn StateStore>> {
    let members = group.clone()?;
    Some(group_store(
        members,
        transport_link((membership, clock), (client, auth)),
    ))
}
