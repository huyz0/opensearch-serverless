//! A node hands its view of the fleet to a peer
//! (`internal:serverless/lease/view`), and takes one from a peer instead of
//! reading the store (ADR 0113).
//!
//! The answer is the leases a node read from the store and the age of that
//! read, so a view never looks younger for having been passed on. A peer in
//! the node's own zone is asked first: a view is some hundred bytes a member
//! and cross-zone traffic is billed. The view crosses the wire deflated,
//! about a fifth of its size. The view is advisory exactly as the refreshed
//! view is: nothing that decides ownership consults it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_cluster::lease::{Membership, PeerView, ViewSource};
use oss_format::NodeLease;
use oss_transport::actions::lease::{VIEW_ACTION, ViewResponse};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, Client, PeerId};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

mod seeds;

pub use seeds::{MAX_ADDRESSES, MAX_BACKOFF, MIN_BACKOFF, Seeds};

/// The longest one pull waits for its answer; a node waits less when its
/// renewal period is short, because the pull runs on the thread that renews.
pub const PULL_TIMEOUT: Duration = Duration::from_millis(500);

/// How many seeds one pull asks at most, each under the pull's timeout, so a
/// pull holds the lease thread at most this many timeouts. Seeds are asked
/// in turn; a pull that got no view starts the seeds' backoff, so the second
/// pull of the same refresh reads the store.
pub const SEED_TRIES: usize = 2;

/// Answers a peer's request with this node's view.
pub struct ViewHandler(pub Arc<Membership>);

impl ViewHandler {
    /// The action it answers.
    pub const ACTION: &'static str = VIEW_ACTION;
}

/// Each lease's bytes, written through one scratch buffer; a lease that
/// does not fit it is left out.
fn encode(leases: &[NodeLease], scratch: &mut [u8]) -> Vec<Vec<u8>> {
    leases
        .iter()
        .filter_map(|lease| {
            let len = lease.write(scratch).ok()?;
            // ALLOC: one lease's bytes a member, each at most MAX_LEASE_BYTES.
            scratch.get(..len).map(<[u8]>::to_vec)
        })
        .collect()
}

impl Handler for ViewHandler {
    fn handle(&self, _request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let view = self
            .0
            .export_view()
            .ok_or_else(|| RemoteException::status("no view yet", "SERVICE_UNAVAILABLE"))?;
        // ALLOC: one scratch buffer an answer, MAX_LEASE_BYTES.
        let mut scratch = vec![0u8; oss_format::MAX_LEASE_BYTES];
        ViewResponse {
            age_millis: view.age_millis,
            index_generation: view.index_generation,
            live: encode(&view.live, &mut scratch),
            dead: encode(&view.dead, &mut scratch),
        }
        .write(out)
        .map_err(|_| RemoteException::status("lease view answer", "INTERNAL_SERVER_ERROR"))
    }
}

/// Pulls a view from the digest writer first when it is in this node's
/// zone, its copies being the freshest, then from a random live peer, one in
/// the node's own zone when there is one, or from a seed when the node knows
/// no peer yet.
pub struct TransportViewSource {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    membership: Arc<Membership>,
    node_id: String,
    timeout: Duration,
    seeds: Option<Seeds>,
}

impl TransportViewSource {
    /// A source for the node `node_id`, finding peers in `membership`.
    pub fn new(
        client: Arc<Client>,
        auth: Arc<Authenticator>,
        membership: Arc<Membership>,
        node_id: &str,
        timeout: Duration,
    ) -> Self {
        Self {
            timeout: timeout.min(PULL_TIMEOUT),
            client,
            auth,
            membership,
            // ALLOC: this node's id, once.
            node_id: node_id.to_owned(),
            seeds: None,
        }
    }

    /// The same source, asking a random one of `seeds` when the node's view
    /// holds no peer: a joiner's first view, or a node that lost every peer.
    #[must_use]
    pub fn with_seeds(mut self, seeds: Option<Seeds>) -> Self {
        self.seeds = seeds;
        self
    }

    /// The view of the first of the next [`SEED_TRIES`] seeds that answers,
    /// at any of its addresses; `None` when there is no seed, the seeds are
    /// waiting out a round that gave nothing, or none gives a view in time.
    /// An address that answers as this node, or as no node, is passed over.
    fn pull_seed(&self) -> Option<PeerView> {
        let seeds = self.seeds.as_ref()?;
        if !seeds.due(Instant::now()) {
            return None;
        }
        let view = (0..SEED_TRIES.min(seeds.len())).find_map(|_| {
            // One timeout a seed: resolving it, each handshake and the ask share it.
            let deadline = Instant::now().checked_add(self.timeout)?;
            seeds.next(self.timeout).into_iter().find_map(|address| {
                let (node_id, ephemeral_id) = self.client.identify(address, deadline).ok()?;
                if node_id.is_empty() || node_id == self.node_id {
                    return None;
                }
                self.ask(address, (&node_id, &ephemeral_id, None), deadline)
            })
        });
        seeds.answered(Instant::now(), view.is_some());
        view
    }

    /// The view of the node `node_id` (process `ephemeral_id`, in `zone`)
    /// at `address`.
    fn ask(
        &self,
        address: SocketAddr,
        (node_id, ephemeral_id, zone): (&str, &str, Option<std::sync::Arc<str>>),
        deadline: Instant,
    ) -> Option<PeerView> {
        let mac = self
            .auth
            .sign(VIEW_ACTION, &[], &identity(node_id, ephemeral_id), &[])?;
        // ALLOC: the MAC header, one entry.
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address,
            // ALLOC: one ephemeral id a call.
            ephemeral_id: Some(ephemeral_id.to_owned()),
            zone,
        };
        let call = Call {
            action: VIEW_ACTION,
            headers: &headers,
            // The answer comes back deflated: a view is some hundred bytes
            // a member, about a fifth of that deflated.
            compress: true,
            deadline,
        };
        let answer = self.client.call(&peer, call, |_| Ok(())).ok()?;
        let view = ViewResponse::read(&mut Input::new(answer.message())).ok()?;
        let parse = |list: Vec<Vec<u8>>| {
            list.iter()
                .filter_map(|b| NodeLease::parse(b).ok())
                .collect::<Vec<_>>()
        };
        Some(PeerView {
            live: parse(view.live),
            dead: parse(view.dead),
            index_generation: view.index_generation,
            age_millis: view.age_millis,
        })
    }
}

/// A random live peer other than `me`: of its own zone when it has one there,
/// else of any.
pub(crate) fn choose<'a>(leases: &'a [NodeLease], me: &str, roll: u64) -> Option<&'a NodeLease> {
    let zone = leases
        .iter()
        .find(|l| l.node_id == me)
        .and_then(NodeLease::zone);
    let peers = |near: bool| {
        leases
            .iter()
            .filter(move |l| l.node_id != me && !l.revoked && (!near || l.zone() == zone))
            .collect::<Vec<_>>()
    };
    let mut candidates = if zone.is_some() {
        peers(true)
    } else {
        Vec::new()
    };
    if candidates.is_empty() {
        candidates = peers(false);
    }
    let len = u64::try_from(candidates.len()).ok()?;
    let at = usize::try_from(roll.checked_rem(len)?).ok()?;
    candidates.get(at).copied()
}

/// The digest writer's lease when it is another live node in this node's
/// zone: a pull from another zone is billed by the byte, so a writer
/// elsewhere is not asked first.
pub(crate) fn near_writer<'a>(
    leases: &'a [NodeLease],
    me: &str,
    writer: &str,
) -> Option<&'a NodeLease> {
    let zone = leases.iter().find(|l| l.node_id == me)?.zone();
    leases
        .iter()
        .find(|l| l.node_id == writer && l.node_id != me && !l.revoked && l.zone() == zone)
}

/// The peer a pull asks: the digest writer when one is named and
/// [`near_writer`] allows it, else [`choose`]'s pick.
pub(crate) fn target<'a>(
    leases: &'a [NodeLease],
    me: &str,
    writer: Option<&str>,
    roll: u64,
) -> Option<&'a NodeLease> {
    writer
        .and_then(|w| near_writer(leases, me, w))
        .or_else(|| choose(leases, me, roll))
}

/// A random number, for which peer or seed is asked.
pub(crate) fn roll() -> u64 {
    use std::hash::BuildHasher;
    std::collections::hash_map::RandomState::new().hash_one(Instant::now())
}

impl ViewSource for TransportViewSource {
    fn pull(&self, attempt: usize) -> Option<PeerView> {
        let leases = self.membership.current();
        let writer = (attempt == 0)
            .then(|| self.membership.digest_writer())
            .flatten();
        let Some(lease) = target(&leases, &self.node_id, writer.as_deref(), roll()) else {
            return self.pull_seed();
        };
        let address: SocketAddr = lease.address.parse().ok()?;
        let deadline = Instant::now().checked_add(self.timeout)?;
        // ALLOC: the peer's zone, one short name a call.
        let zone = lease.zone().map(std::sync::Arc::from);
        self.ask(
            address,
            (&lease.node_id, &lease.ephemeral_id, zone),
            deadline,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_blob::{BlobStore, Emulator};
    use oss_cluster::lease::{LeaseConfig, SystemClock};
    use oss_transport::frame::VariableHeader;
    use oss_transport::version::WireVersion;

    fn lease(id: &str, zone: Option<&str>) -> NodeLease {
        let mut lease = NodeLease::new(id, &format!("e{id}"), &format!("127.0.0.1:{}", 9300), 0);
        lease.set_roles(["search".to_owned()]);
        if let Some(zone) = zone {
            lease.set_zone(Some(zone.to_owned()));
        }
        lease
    }

    #[test]
    fn a_peer_of_the_own_zone_is_chosen_first_and_never_this_node_or_a_revoked_one() {
        let mut revoked = lease("d", Some("a"));
        revoked.revoked = true;
        let leases = [
            lease("me", Some("a")),
            lease("b", Some("b")),
            lease("c", Some("a")),
            revoked,
        ];
        for roll in 0..64 {
            assert_eq!(
                choose(&leases, "me", roll).map(|l| l.node_id.as_str()),
                Some("c")
            );
        }
        let other_zones = [
            lease("me", Some("a")),
            lease("b", Some("b")),
            lease("e", Some("c")),
        ];
        let seen: std::collections::BTreeSet<_> = (0..8)
            .filter_map(|r| choose(&other_zones, "me", r).map(|l| l.node_id.clone()))
            .collect();
        assert_eq!(seen.len(), 2, "any zone when none is near");
        let unzoned = [lease("me", None), lease("b", None)];
        assert_eq!(
            choose(&unzoned, "me", 5).map(|l| l.node_id.as_str()),
            Some("b")
        );
        assert!(choose(&[lease("me", None)], "me", 0).is_none(), "alone");
    }

    #[test]
    fn the_digest_writer_is_asked_first_only_from_its_own_zone() {
        let mut revoked = lease("w", Some("a"));
        revoked.revoked = true;
        let near = |leases: &[NodeLease], me: &str| {
            near_writer(leases, me, "w").map(|l| l.node_id.clone())
        };
        let zoned = [
            lease("w", Some("a")),
            lease("me", Some("a")),
            lease("far", Some("b")),
        ];
        assert_eq!(near(&zoned, "me").as_deref(), Some("w"));
        assert_eq!(near(&zoned, "far"), None, "another zone");
        assert_eq!(near(&zoned, "w"), None, "this node writes it");
        assert_eq!(
            near(&[revoked, lease("me", Some("a"))], "me"),
            None,
            "revoked"
        );
        assert_eq!(near(&[lease("me", Some("a"))], "me"), None, "not listed");
        let unzoned = [lease("w", None), lease("me", None)];
        assert_eq!(near(&unzoned, "me").as_deref(), Some("w"), "one zone");
        let with_peer = [
            lease("w", Some("a")),
            lease("me", Some("a")),
            lease("c", Some("a")),
            lease("far", Some("b")),
            lease("far2", Some("b")),
        ];
        let id = |l: Option<&NodeLease>| l.map(|l| l.node_id.clone());
        for roll in 0..16 {
            assert_eq!(
                id(target(&with_peer, "me", Some("w"), roll)).as_deref(),
                Some("w")
            );
            assert_ne!(
                id(target(&with_peer, "far", Some("w"), roll)).as_deref(),
                Some("w"),
                "another zone's writer is not asked: a peer of the own zone is"
            );
            assert!(target(&with_peer, "far", Some("w"), roll).is_some());
            assert!(target(&with_peer, "me", None, roll).is_some(), "none named");
        }
    }

    #[test]
    fn the_handler_answers_the_view_it_holds_and_refuses_before_it_has_one() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let membership = Arc::new(
            Membership::new(
                store,
                "d/",
                Arc::new(SystemClock),
                LeaseConfig {
                    ttl_millis: 60_000,
                    max_members: 8,
                    conditional_deletes: false,
                },
            )
            .expect("membership"),
        );
        let handler = ViewHandler(Arc::clone(&membership));
        let variable = VariableHeader::default();
        let request = Request {
            action: ViewHandler::ACTION,
            variable: &variable,
            message: &[],
            version: WireVersion::SHELL,
        };
        let mut sink = Vec::new();
        assert!(
            handler
                .handle(&request, &mut Output::new(&mut sink, 1 << 16))
                .is_err()
        );
        membership.renew(&lease("n1", None)).expect("renew");
        membership.refresh().expect("refresh");
        let mut sink = Vec::new();
        handler
            .handle(&request, &mut Output::new(&mut sink, 1 << 16))
            .expect("answers");
        let view = ViewResponse::read(&mut Input::new(&sink)).expect("view");
        assert_eq!(view.live.len(), 1);
        assert!(NodeLease::parse(&view.live[0]).expect("lease").node_id == "n1");
        assert!(view.age_millis >= 0);
    }
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod wire_tests;
