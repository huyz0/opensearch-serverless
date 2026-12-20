//! Sending a hint: queued from any thread, sent from one of its own.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use oss_transport::actions::meta::{CHANGED_ACTION, ChangedRequest};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, Client, PeerId};
use oss_transport::stream::Output;

use super::relay::{FANOUT, HOPS, ORIGIN_FANOUT, Relay, Seen, new_id, pick};
use super::{MAX_TOPICS, SEND_TIMEOUT};
use crate::push_link::Leases;

#[derive(Default)]
struct Pending {
    running: bool,
    /// The hint to send for each topic: its id and the hops it has left.
    topics: HashMap<String, (u64, u8, usize)>,
}

/// Sends the hint, signed as every transport call is, from a thread of its
/// own: the caller is a request, and never waits on a peer.
pub struct Hinter<L> {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    leases: L,
    node_id: String,
    seen: Arc<Seen>,
    pending: Mutex<Pending>,
}

impl<L: Leases + 'static> Hinter<L> {
    /// A hinter for the node `node_id`, finding peers in `leases`, and
    /// remembering in `seen` the hints it made.
    pub fn new(
        client: Arc<Client>,
        auth: Arc<Authenticator>,
        leases: L,
        node_id: &str,
        seen: Arc<Seen>,
    ) -> Self {
        Self {
            client,
            auth,
            leases,
            // ALLOC: this node's id, once.
            node_id: node_id.to_owned(),
            seen,
            pending: Mutex::new(Pending::default()),
        }
    }

    /// Queues a new hint of `topic` for the peers: hints that arrive while
    /// one is being sent go out together, one a topic. Past [`MAX_TOPICS`]
    /// queued the hint is dropped, and the peers' polls cover it.
    pub fn notify(self: &Arc<Self>, topic: &str) {
        let id = new_id();
        self.seen.first(topic, id);
        self.queue(topic, id, HOPS, ORIGIN_FANOUT);
    }

    fn queue(self: &Arc<Self>, topic: &str, id: u64, ttl: u8, fanout: usize) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if pending.topics.len() >= MAX_TOPICS && !pending.topics.contains_key(topic) {
            return;
        }
        // ALLOC: one topic name, at most MAX_TOPICS queued.
        pending
            .topics
            .entry(topic.to_owned())
            .or_insert((id, ttl, fanout));
        if pending.running {
            return;
        }
        pending.running = true;
        let me = Arc::clone(self);
        if std::thread::Builder::new()
            .name("meta-hint".to_owned())
            .spawn(move || me.drain())
            .is_err()
        {
            pending.running = false;
        }
    }

    fn drain(&self) {
        loop {
            let topics = {
                let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
                if pending.topics.is_empty() {
                    pending.running = false;
                    return;
                }
                std::mem::take(&mut pending.topics)
            };
            for (topic, (id, ttl, fanout)) in topics {
                self.send(&topic, id, ttl, fanout);
            }
        }
    }

    /// Tells up to `fanout` random live peers, one after another, with `ttl`
    /// hops left for them to pass it on; gives how many answered.
    pub fn send(&self, topic: &str, id: u64, ttl: u8, fanout: usize) -> usize {
        let leases = self.leases.current();
        pick(&leases, &self.node_id, fanout)
            .into_iter()
            .filter(|l| self.tell(l, topic, id, ttl).is_some())
            .count()
    }

    fn tell(&self, lease: &oss_format::NodeLease, topic: &str, id: u64, ttl: u8) -> Option<()> {
        let address: SocketAddr = lease.address.parse().ok()?;
        // ALLOC: one hint message, at most MAX_TOPIC_BYTES plus its length.
        let mut message = Vec::new();
        ChangedRequest {
            // ALLOC: the topic name, a message.
            topic: topic.to_owned(),
            id,
            ttl,
        }
        .write(&mut Output::new(&mut message, 256))
        .ok()?;
        let mac = self.auth.sign(
            CHANGED_ACTION,
            &message,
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
            action: CHANGED_ACTION,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(SEND_TIMEOUT)?,
        };
        self.client
            .call(&peer, call, |out| out.bytes(&message))
            .ok()
            .map(drop)
    }
}

impl<L: Leases + 'static> Relay for Arc<Hinter<L>> {
    fn pass_on(&self, topic: &str, id: u64, ttl: u8) {
        self.queue(topic, id, ttl, FANOUT);
    }
}
