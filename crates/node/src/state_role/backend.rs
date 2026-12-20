//! The plugins' registers on the state group (`serverless.state.backend` =
//! `group`): a client of the root and range groups, reached over the signed transport
//! by any node, voter or not.

use std::sync::{Arc, OnceLock};

use oss_blob::state::StateStore;
use oss_cluster::lease::{LeaseClock, Membership};
use oss_state::NodeId;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use oss_state::ranges::RangeStore;

use super::address_book::AddressBook;
use super::client::ClientSettings;
use super::link::{PeerProcess, TransportLink};
use super::node_groups::NodeGroups;

/// The root group every voter boots: the map of ranges, no registers.
pub const BOOT_GROUP: u64 = 1;

/// The first range group every voter boots on its first start: it holds the
/// plugins' registers until it splits.
pub const FIRST_RANGE: u64 = 2;

/// The membership a link finds peers' leases in, set once it exists: with
/// leases on the group the group's link is built before the membership
/// over it, and answers from listed addresses until then.
pub type LeaseView = Arc<OnceLock<Arc<Membership>>>;

/// A view already holding `membership`.
#[must_use]
pub fn lease_view(membership: &Arc<Membership>) -> LeaseView {
    let view = LeaseView::default();
    view.set(Arc::clone(membership)).ok();
    view
}

/// A link that calls the peers the membership in `view` holds live leases
/// of, and a member no live lease names at the address `addresses` lists
/// for it.
#[must_use]
pub fn transport_link(
    (view, clock): (&LeaseView, &Arc<dyn LeaseClock>),
    (client, auth): (&Arc<Client>, &Arc<Authenticator>),
    addresses: &[(String, String)],
) -> Arc<TransportLink> {
    let (view, clock) = (Arc::clone(view), Arc::clone(clock));
    // ALLOC: one book a link, at its start.
    let book = Arc::new(AddressBook::over(addresses, Arc::clone(client)));
    Arc::new(
        TransportLink::new(
            Arc::clone(client),
            Arc::clone(auth),
            Box::new(move |node: &str| {
                let now = clock.now_millis();
                view.get()?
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
        )
        .with_addresses(book),
    )
}

/// The plugins' registers as one store over the root group and the range
/// groups it names, asked through `members`; the first range (group
/// [`FIRST_RANGE`]) is made when the root has no map.
#[must_use]
pub fn group_store(
    members: Vec<(NodeId, String)>,
    link: Arc<TransportLink>,
) -> Arc<dyn StateStore> {
    // ALLOC: one store a node, at its start.
    Arc::new(
        RangeStore::new(NodeGroups::new(members, link, ClientSettings::default()))
            .with_first_range(FIRST_RANGE),
    )
}

/// The plugins' registers on the group, when the node's settings say so.
#[must_use]
pub fn group_backend(
    group: &Option<Vec<(NodeId, String)>>,
    addresses: &[(String, String)],
    (view, clock, client, auth): (
        &LeaseView,
        &Arc<dyn LeaseClock>,
        &Arc<Client>,
        &Arc<Authenticator>,
    ),
) -> Option<Arc<dyn StateStore>> {
    let members = group.clone()?;
    Some(group_store(
        members,
        transport_link((view, clock), (client, auth), addresses),
    ))
}
