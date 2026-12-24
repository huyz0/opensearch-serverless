//! `PeerFinder`: while the node has no cluster manager, probe the seed
//! addresses and the last known managers, ask each cluster-manager-eligible
//! peer whom it knows, and report a peer that says it is the active
//! manager.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::stream::TaskId;

use super::outbox::{Outbox, Purpose};
use super::{Effect, is_cluster_manager_eligible, same_node};
use crate::actions::REQUEST_PEERS;
use crate::settings::{CoordinationSettings, Millis};
use crate::wire::{PeersRequest, PeersResponse};

/// The most addresses probed at once: seeds plus every eligible node a
/// peer names.
pub(crate) const MAX_PEERS: usize = 1_024;

/// An address as `TransportAddress.equals` compares it.
type Key = (IpAddr, i32);

fn key(address: &TransportAddress) -> Key {
    (address.ip, address.port)
}

/// One probed address.
#[derive(Debug)]
struct Peer {
    address: TransportAddress,
    /// The node there, once connected and found eligible.
    node: Option<DiscoveryNode>,
    /// Whether the connection to it dropped (it is removed at the next
    /// wake-up, as the Java checks `nodeConnected` then).
    disconnected: bool,
    peers_in_flight: bool,
}

/// The peer finder's state.
#[derive(Debug)]
pub(crate) struct PeerFinder {
    active: bool,
    local: TransportAddress,
    peers: BTreeMap<Key, Peer>,
    seeds: Vec<TransportAddress>,
    last_accepted_managers: Vec<DiscoveryNode>,
    leader: Option<DiscoveryNode>,
    next_wake: Option<Millis>,
}

impl PeerFinder {
    pub(crate) fn new(local: TransportAddress, seeds: Vec<TransportAddress>) -> Self {
        Self {
            active: false,
            local,
            peers: BTreeMap::new(),
            seeds,
            last_accepted_managers: Vec::new(),
            leader: None,
            next_wake: None,
        }
    }

    pub(crate) fn set_seeds(&mut self, seeds: Vec<TransportAddress>) {
        self.seeds = seeds;
    }

    pub(crate) fn next_wake(&self) -> Option<Millis> {
        self.next_wake
    }

    /// `activate`: start probing from the last accepted state's managers.
    pub(crate) fn activate(&mut self, managers: Vec<DiscoveryNode>, ctx: &mut Ctx<'_>) {
        self.active = true;
        self.last_accepted_managers = managers;
        self.leader = None;
        self.wake_up(ctx);
    }

    /// `deactivate`: stop probing; answer peers requests with `leader`.
    pub(crate) fn deactivate(&mut self, leader: DiscoveryNode, out: &mut Outbox) {
        self.active = false;
        self.release_all(out);
        self.next_wake = None;
        self.leader = Some(leader);
    }

    /// `handleWakeUp`: drop disconnected peers, ask the connected ones
    /// again, probe the managers and seeds, and schedule the next round.
    pub(crate) fn wake_up(&mut self, ctx: &mut Ctx<'_>) {
        if !self.active {
            self.release_all(ctx.out);
            self.next_wake = None;
            return;
        }
        let dropped: Vec<Key> = self
            .peers
            .iter()
            .filter(|(_, peer)| peer.disconnected)
            .map(|(key, _)| *key)
            .collect();
        for k in dropped {
            self.release(k, ctx.out);
        }
        let ask: Vec<Key> = self
            .peers
            .iter()
            .filter(|(_, peer)| peer.node.is_some() && !peer.peers_in_flight)
            .map(|(key, _)| *key)
            .collect();
        for key in ask {
            self.request_peers(key, ctx);
        }
        let managers: Vec<TransportAddress> = self
            .last_accepted_managers
            .iter()
            .map(|node| node.address.clone())
            .collect();
        for address in managers.iter().chain(self.seeds.clone().iter()) {
            self.start_probe(address, ctx.out);
        }
        self.next_wake = Some(ctx.now.saturating_add(ctx.settings.find_peers_interval));
    }

    /// Forgets a peer and tells the host discovery no longer needs its
    /// connection (`Peer.closeConnection`).
    fn release(&mut self, k: Key, out: &mut Outbox) {
        if let Some(peer) = self.peers.remove(&k) {
            out.push(Effect::Release {
                address: peer.address,
            });
        }
    }

    fn release_all(&mut self, out: &mut Outbox) {
        let keys: Vec<Key> = self.peers.keys().copied().collect();
        for k in keys {
            self.release(k, out);
        }
    }

    /// `startProbe`: connect to an address not yet known.
    fn start_probe(&mut self, address: &TransportAddress, out: &mut Outbox) {
        if !self.active
            || key(address) == key(&self.local)
            || self.peers.contains_key(&key(address))
        {
            return;
        }
        if self.peers.len() >= MAX_PEERS {
            return;
        }
        self.peers.insert(
            key(address),
            Peer {
                address: address.clone(),
                node: None,
                disconnected: false,
                peers_in_flight: false,
            },
        );
        out.push(Effect::Connect {
            address: address.clone(),
        });
    }

    /// The host connected to `address` and the handshake named `node`.
    pub(crate) fn connected(
        &mut self,
        address: &TransportAddress,
        node: DiscoveryNode,
        ctx: &mut Ctx<'_>,
    ) {
        let k = key(address);
        let Some(peer) = self.peers.get_mut(&k) else {
            return;
        };
        if peer.node.is_some() {
            return;
        }
        // The Java's connector refuses a node that cannot be elected.
        if !is_cluster_manager_eligible(&node) {
            self.release(k, ctx.out);
            return;
        }
        peer.node = Some(node);
        self.request_peers(k, ctx);
    }

    /// The host could not connect to `address`.
    pub(crate) fn connect_failed(&mut self, address: &TransportAddress) {
        let k = key(address);
        if self.peers.get(&k).is_some_and(|peer| peer.node.is_none()) {
            self.peers.remove(&k);
        }
    }

    /// The connection to a node dropped.
    pub(crate) fn disconnected(&mut self, node: &DiscoveryNode) {
        for peer in self.peers.values_mut() {
            if peer
                .node
                .as_ref()
                .is_some_and(|known| same_node(known, node))
            {
                peer.disconnected = true;
            }
        }
    }

    fn request_peers(&mut self, k: Key, ctx: &mut Ctx<'_>) {
        let known = self.found();
        let Some(peer) = self.peers.get_mut(&k) else {
            return;
        };
        let Some(node) = peer.node.clone() else {
            return;
        };
        let request = PeersRequest {
            parent: TaskId::EMPTY,
            source: ctx.local.clone(),
            known_peers: known,
        };
        let deadline = ctx.now.saturating_add(ctx.settings.request_peers_timeout);
        let sent = ctx.out.call(
            &node,
            REQUEST_PEERS,
            Purpose::Peers(peer.address.clone()),
            Some(deadline),
            |out| request.write(out),
        );
        peer.peers_in_flight = sent.is_some();
    }

    /// A peers response from the peer at `address`; the active manager
    /// and its term when that peer says it is the manager.
    pub(crate) fn answered(
        &mut self,
        address: &TransportAddress,
        response: Option<PeersResponse>,
        out: &mut Outbox,
    ) -> Option<(DiscoveryNode, i64)> {
        if let Some(peer) = self.peers.get_mut(&key(address)) {
            peer.peers_in_flight = false;
        }
        let response = response?;
        if !self.active {
            return None;
        }
        let asked = self.peers.get(&key(address))?.node.clone()?;
        if let Some(manager) = &response.cluster_manager {
            self.start_probe(&manager.address, out);
        }
        for known in &response.known_peers {
            self.start_probe(&known.address, out);
        }
        match response.cluster_manager {
            Some(manager) if same_node(&manager, &asked) => Some((asked, response.term)),
            _ => None,
        }
    }

    /// `handlePeersRequest`: what this node answers a peer that asks.
    pub(crate) fn handle_request(
        &mut self,
        request: &PeersRequest,
        term: i64,
        out: &mut Outbox,
    ) -> PeersResponse {
        let known_peers = if self.active {
            if is_cluster_manager_eligible(&request.source) {
                self.start_probe(&request.source.address, out);
            }
            for peer in &request.known_peers {
                self.start_probe(&peer.address, out);
            }
            self.found()
        } else {
            Vec::new()
        };
        PeersResponse {
            cluster_manager: self.leader.clone(),
            known_peers,
            term,
        }
    }

    /// `getFoundPeers`: the eligible nodes connected, once each.
    pub(crate) fn found(&self) -> Vec<DiscoveryNode> {
        // ALLOC: at most MAX_PEERS ids and nodes.
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut found: Vec<DiscoveryNode> = Vec::new();
        for node in self.peers.values().filter_map(|peer| peer.node.as_ref()) {
            if seen.insert(node.ephemeral_id.as_str()) {
                found.push(node.clone());
            }
        }
        found
    }
}

/// What a peer-finder step needs from the follower.
pub(crate) struct Ctx<'a> {
    pub(crate) now: Millis,
    pub(crate) local: &'a DiscoveryNode,
    pub(crate) settings: &'a CoordinationSettings,
    pub(crate) out: &'a mut Outbox,
}
