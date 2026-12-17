//! A node hands its view of the fleet to a peer
//! (`internal:serverless/lease/view`), and takes one from a peer instead of
//! reading the store (ADR 0113).
//!
//! The answer is the leases a node read from the store and the age of that
//! read, so a view never looks younger for having been passed on. A peer in
//! the node's own zone is asked first: a view is some hundred bytes a member
//! and cross-zone traffic is billed. The view is advisory exactly as the
//! refreshed view is: nothing that decides ownership consults it.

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

/// The longest one pull waits for its answer; a node waits less when its
/// renewal period is short, because the pull runs on the thread that renews.
pub const PULL_TIMEOUT: Duration = Duration::from_millis(500);

/// Answers a peer's request with this node's view.
pub struct ViewHandler(pub Arc<Membership>);

impl ViewHandler {
    /// The action it answers.
    pub const ACTION: &'static str = VIEW_ACTION;
}

fn bytes_of(lease: &NodeLease) -> Option<Vec<u8>> {
    // ALLOC: one lease buffer a member, at most MAX_LEASE_BYTES.
    let mut buf = vec![0u8; oss_format::MAX_LEASE_BYTES];
    let len = lease.write(&mut buf).ok()?;
    buf.truncate(len);
    Some(buf)
}

impl Handler for ViewHandler {
    fn handle(&self, _request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let view = self
            .0
            .export_view()
            .ok_or_else(|| RemoteException::status("no view yet", "SERVICE_UNAVAILABLE"))?;
        let encode = |leases: &[NodeLease]| leases.iter().filter_map(bytes_of).collect::<Vec<_>>();
        ViewResponse {
            age_millis: view.age_millis,
            index_generation: view.index_generation,
            live: encode(&view.live),
            dead: encode(&view.dead),
        }
        .write(out)
        .map_err(|_| RemoteException::status("lease view answer", "INTERNAL_SERVER_ERROR"))
    }
}

/// Pulls a view from the digest writer first when it is in this node's
/// zone, its copies being the freshest, then from a random live peer, one in
/// the node's own zone when there is one.
pub struct TransportViewSource {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    membership: Arc<Membership>,
    node_id: String,
    timeout: Duration,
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
        }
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

fn roll() -> u64 {
    use std::hash::BuildHasher;
    std::collections::hash_map::RandomState::new().hash_one(Instant::now())
}

impl ViewSource for TransportViewSource {
    fn pull(&self, attempt: usize) -> Option<PeerView> {
        let leases = self.membership.current();
        let writer = (attempt == 0)
            .then(|| self.membership.digest_writer())
            .flatten();
        let lease = target(&leases, &self.node_id, writer.as_deref(), roll())?;
        let address: SocketAddr = lease.address.parse().ok()?;
        let mac = self.auth.sign(
            VIEW_ACTION,
            &[],
            &identity(&lease.node_id, &lease.ephemeral_id),
            &[],
        )?;
        // ALLOC: the MAC header, one entry.
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address,
            // ALLOC: one ephemeral id a call.
            ephemeral_id: Some(lease.ephemeral_id.clone()),
            // ALLOC: the peer's zone, one short name a call.
            zone: lease.zone().map(std::sync::Arc::from),
        };
        let call = Call {
            action: VIEW_ACTION,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(self.timeout)?,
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
