//! The transport side of a heartbeat: a signed ping, and a signed request
//! that a peer ping a node on this node's behalf.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_cluster::lease::verdict::Probe;
use oss_format::NodeLease;
use oss_transport::actions::lease::{
    DEAD_ACTION, HEARTBEAT_ACTION, HeartbeatAck, HeartbeatRequest,
};
use oss_transport::actions::probe::{PROBE_ACTION, ProbeAnswer, ProbeRequest};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, Client, PeerId};
use oss_transport::stream::{Input, Output};

/// How long one ping waits for its ack.
pub(super) const PING_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a dead notice waits: it is best effort, and a node that is dead
/// in fact (the usual case) must not hold the verdict thread for a ping's wait.
const NOTICE_TIMEOUT: Duration = Duration::from_millis(200);

/// The largest ping message.
const MAX_PING_BYTES: usize = 256;

/// Sends one ping and gives the ack, or `None` for no answer.
pub trait Ping: Send + Sync {
    /// Pings the process `lease` names.
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck>;

    /// Asks the peer `via` to ping `target` and says what it found; a peer
    /// that does not answer says nothing of the target.
    fn probe(&self, _via: &NodeLease, _target: &NodeLease) -> Probe {
        Probe::Unreachable
    }

    /// Ends the calls waiting on the process `lease` names: it was judged dead.
    fn end_calls_to(&self, _lease: &NodeLease) {}

    /// Tells the peer `peer` that a verdict declared the process `dead`
    /// names dead, so it reads the fleet's leases again at once.
    fn tell_dead_to(&self, _peer: &NodeLease, _dead: &NodeLease) {}

    /// Tells the process `lease` names that a verdict declared it dead; one
    /// message, no answer is waited on past the ping's timeout.
    fn notify_dead(&self, _lease: &NodeLease) {}
}

/// Pings over the transport, signed as every lease action is.
pub(in crate::boot) struct Wire {
    pub(super) client: Arc<Client>,
    pub(super) auth: Arc<Authenticator>,
    pub(super) node_id: String,
}

impl Wire {
    /// A wire for the node `node_id`, pinging through `client`.
    pub(in crate::boot) fn new(
        client: &Arc<Client>,
        auth: &Arc<Authenticator>,
        node_id: &str,
    ) -> Self {
        Self {
            client: Arc::clone(client),
            auth: Arc::clone(auth),
            node_id: node_id.to_owned(), // ALLOC: this node's id, once.
        }
    }

    /// Sends `message` as `action` to the process `lease` names, signed, and
    /// reads the answer with `read`; `None` for no answer or one that does
    /// not read.
    fn call<T>(
        &self,
        lease: &NodeLease,
        action: &'static str,
        message: &[u8],
        timeout: Duration,
        read: impl FnOnce(&[u8]) -> Option<T>,
    ) -> Option<T> {
        let address: SocketAddr = lease.address.parse().ok()?;
        let mac = self.auth.sign(
            action,
            message,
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
            action,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(timeout)?,
        };
        let answer = self
            .client
            .call(&peer, call, |out| out.bytes(message))
            .ok()?;
        read(answer.message())
    }
}

impl Ping for Wire {
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
        // ALLOC: one ping message, at most MAX_PING_BYTES.
        let mut message = Vec::new();
        HeartbeatRequest {
            // ALLOC: this node's id and the pinged process's id, a message.
            from: self.node_id.clone(),
            ephemeral_id: lease.ephemeral_id.clone(),
        }
        .write(&mut Output::new(&mut message, MAX_PING_BYTES))
        .ok()?;
        self.call(lease, HEARTBEAT_ACTION, &message, PING_TIMEOUT, |b| {
            HeartbeatAck::read(&mut Input::new(b)).ok()
        })
    }

    fn notify_dead(&self, lease: &NodeLease) {
        // ALLOC: one notice, at most MAX_PING_BYTES.
        let mut message = Vec::new();
        let written = HeartbeatRequest {
            // ALLOC: this node's id and the notified process's id, a message.
            from: self.node_id.clone(),
            ephemeral_id: lease.ephemeral_id.clone(),
        }
        .write(&mut Output::new(&mut message, MAX_PING_BYTES));
        if written.is_ok() {
            let _ = self.call(lease, DEAD_ACTION, &message, NOTICE_TIMEOUT, |_| Some(()));
        }
    }

    fn end_calls_to(&self, lease: &NodeLease) {
        if let Ok(address) = lease.address.parse() {
            self.client.close_peer(address, &lease.ephemeral_id);
        }
    }

    fn tell_dead_to(&self, peer: &NodeLease, dead: &NodeLease) {
        // ALLOC: one notice, at most MAX_PING_BYTES.
        let mut message = Vec::new();
        let written = HeartbeatRequest {
            // ALLOC: this node's id and the dead process's id, a message.
            from: self.node_id.clone(),
            ephemeral_id: dead.ephemeral_id.clone(),
        }
        .write(&mut Output::new(&mut message, MAX_PING_BYTES));
        if written.is_ok() {
            let _ = self.call(peer, DEAD_ACTION, &message, NOTICE_TIMEOUT, |_| Some(()));
        }
    }

    fn probe(&self, via: &NodeLease, target: &NodeLease) -> Probe {
        // ALLOC: one probe message, at most MAX_PING_BYTES.
        let mut message = Vec::new();
        let written = ProbeRequest {
            // ALLOC: three ids, a message.
            from: self.node_id.clone(),
            target: target.node_id.clone(),
            ephemeral_id: target.ephemeral_id.clone(),
        }
        .write(&mut Output::new(&mut message, MAX_PING_BYTES));
        if written.is_err() {
            return Probe::Unreachable;
        }
        // The prober's own ping takes up to PING_TIMEOUT, and its connect and
        // answer can run past it, so the call to it waits a second longer.
        let wait = PING_TIMEOUT.saturating_add(Duration::from_secs(1));
        match self.call(via, PROBE_ACTION, &message, wait, |b| {
            ProbeAnswer::read(&mut Input::new(b)).ok()
        }) {
            Some(ProbeAnswer { answered: true }) => Probe::Answered,
            Some(ProbeAnswer { answered: false }) => Probe::Silent,
            None => Probe::Unreachable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DeadHandler, HeartbeatHandler, ProbeHandler};
    use super::*;
    use oss_blob::{BlobStore, Emulator};
    use oss_cluster::lease::{LeaseConfig, Membership, SystemClock};
    use oss_transport::auth::Guarded;
    use oss_transport::node::{DiscoveryNode, TransportAddress};
    use oss_transport::server::{Handlers, Server, ServerConfig};

    const SECRET: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    struct Secret;

    impl oss_transport::auth::SecretSource for Secret {
        fn secrets(&self) -> Option<Arc<oss_transport::auth::Secrets>> {
            Some(Arc::new(oss_transport::auth::Secrets {
                generation: 1,
                current: SECRET.to_owned(),
                previous: None,
                rotated_at_millis: 0,
            }))
        }

        fn refresh(&self) {}
    }

    fn auth(who: &str) -> Arc<Authenticator> {
        Arc::new(Authenticator::new(
            oss_transport::auth::AuthConfig {
                identity: who.to_owned(),
                window_millis: 60_000,
                replay_capacity: 64,
            },
            Arc::new(Secret),
            Arc::new(|| 1_000_000),
        ))
    }

    fn budget() -> oss_mem::MemoryBudget {
        let config = oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(oss_mem::Pool::Transport, 64 << 20)
            .expect("fits");
        oss_mem::MemoryBudget::new(&config)
    }

    /// A membership the node `own` is enrolled in, which also holds `other`
    /// (id, process, address) when given.
    fn membership(own: (&str, &str), other: Option<(&str, &str, &str)>) -> Arc<Membership> {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let make = || {
            Arc::new(
                Membership::new(
                    Arc::clone(&store),
                    "d/",
                    Arc::new(SystemClock),
                    LeaseConfig {
                        ttl_millis: 60_000,
                        max_members: 8,
                        conditional_deletes: false,
                    },
                )
                .expect("membership"),
            )
        };
        let (mine, theirs) = (make(), make());
        if let Some((id, process, address)) = other {
            theirs
                .renew(&NodeLease::new(id, process, address, 0))
                .expect("renew");
        }
        mine.renew(&NodeLease::new(own.0, own.1, "127.0.0.1:1", 0))
            .expect("renew");
        mine.refresh().expect("refresh");
        mine
    }

    fn wire() -> Wire {
        let client = Arc::new(Client::new(
            oss_transport::client::ClientConfig::default(),
            budget(),
        ));
        Wire::new(&client, &auth("w"), "w")
    }

    /// The node `id` of process `process` over a real socket, answering `action` with `handler`.
    fn serve(
        (id, process): (&str, &str),
        action: &str,
        handler: impl oss_transport::server::Handler + 'static,
    ) -> Server {
        let mut handlers: Handlers = std::collections::HashMap::new();
        handlers.insert(
            action.into(),
            Arc::new(Guarded::new(auth(&identity(id, process)), handler)),
        );
        let node = DiscoveryNode {
            name: id.into(),
            id: id.into(),
            ephemeral_id: process.into(),
            host_name: "127.0.0.1".into(),
            host_address: "127.0.0.1".into(),
            address: TransportAddress {
                ip: "127.0.0.1".parse().expect("ip"),
                host: "127.0.0.1".into(),
                port: 9300,
            },
            stream_address: None,
            attributes: Vec::new(),
            roles: vec![oss_transport::node::NodeRole::data()],
            version: oss_transport::version::WireVersion::SHELL,
        };
        Server::bind(
            "127.0.0.1:0".parse().expect("addr"),
            ServerConfig::new(node, "cluster", 4),
            budget(),
            handlers,
        )
        .expect("binds")
    }

    #[test]
    fn a_ping_over_a_real_socket_is_signed_answered_and_names_the_process() {
        let server = serve(
            ("n0", "e0"),
            HEARTBEAT_ACTION,
            HeartbeatHandler(membership(("n0", "e0"), None)),
        );
        let mut target = NodeLease::new("n0", "e0", &server.address().to_string(), 0);
        let ack = wire().ping(&target).expect("answers");
        assert!(ack.same_process);
        target.ephemeral_id = "an-earlier-process".to_owned();
        // The server's guard names the process it is, so a ping for another is refused.
        assert!(wire().ping(&target).is_none_or(|a| !a.same_process));
        let gone = NodeLease::new("n0", "e0", "127.0.0.1:1", 0);
        assert!(wire().ping(&gone).is_none(), "nothing listens there");
    }

    #[test]
    fn a_probe_over_a_real_socket_says_whether_the_peer_reached_the_target() {
        let target = serve(
            ("n1", "e1"),
            HEARTBEAT_ACTION,
            HeartbeatHandler(membership(("n1", "e1"), None)),
        );
        let relay = |n1_address: &str| {
            serve(
                ("n0", "e0"),
                PROBE_ACTION,
                ProbeHandler::new(
                    membership(("n0", "e0"), Some(("n1", "e1", n1_address))),
                    Arc::new(wire()),
                ),
            )
        };
        let asked = |relay: &Server, process: &str| {
            let via = NodeLease::new("n0", "e0", &relay.address().to_string(), 0);
            wire().probe(&via, &NodeLease::new("n1", process, "127.0.0.1:2", 0))
        };
        let reaches = relay(&target.address().to_string());
        assert_eq!(asked(&reaches, "e1"), Probe::Answered);
        let blind = relay("127.0.0.1:1");
        assert_eq!(
            asked(&blind, "e1"),
            Probe::Silent,
            "the relay heard nothing"
        );
        assert_eq!(
            asked(&reaches, "an-earlier-process"),
            Probe::Unreachable,
            "a relay that does not know the process says nothing of it"
        );
        let nobody = NodeLease::new("n0", "e0", "127.0.0.1:1", 0);
        assert_eq!(
            wire().probe(&nobody, &NodeLease::new("n1", "e1", "127.0.0.1:2", 0)),
            Probe::Unreachable
        );
    }

    #[test]
    fn a_dead_notice_over_a_real_socket_reaches_the_process_named_and_no_other() {
        let own = membership(("n0", "e0"), None);
        let server = serve(
            ("n0", "e0"),
            DEAD_ACTION,
            DeadHandler(Arc::clone(&own), None),
        );
        let address = server.address().to_string();
        wire().notify_dead(&NodeLease::new("n0", "an-earlier-process", &address, 0));
        // A moment its lease is good by its expiry, whatever its stamp.
        let held = own.own_expires_at_millis().saturating_sub(30_000);
        assert!(!own.take_renewal_request(), "another process is not told");
        assert!(own.self_valid_at(held), "nor stops holding its lease");
        wire().notify_dead(&NodeLease::new("n0", "e0", &address, 0));
        assert!(
            own.take_renewal_request(),
            "the process named renews at once"
        );
        assert!(!own.self_valid_at(held), "and stops holding its lease good");
        // Nobody listening is not an error: the notice is best effort.
        wire().notify_dead(&NodeLease::new("n0", "e0", "127.0.0.1:1", 0));
    }
}
