//! The many groups as a client sees them ([ADR 0906]): the seam
//! [`oss_state::ranges::RangeStore`] needs, over the transport. Each group
//! has a client that finds its leader; a child's client asks only the
//! replicas the split named, because the others hold no such group.
//!
//! [ADR 0906]: ../../../../docs/adr/0906-the-state-role-splits-its-keys-into-ranges.md

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_state::NodeId;
use oss_state::command::{Query, Reply};
use oss_state::ranges::{Groups, ROOT};
use oss_state::store::Exchange;
use oss_state::wire::Request;

use super::client::{ClientSettings, Group};
use super::link::Peer;
use super::places::Places;
use super::roster::Roster;

/// Clients kept, one a group; the groups a node holds are far fewer.
const MAX_CLIENTS: usize = 256;

/// Groups reached over the transport.
pub struct NodeGroups {
    roster: Arc<Roster>,
    // The pool data groups are placed on, read through group 1.
    places: Arc<Places>,
    peer: Arc<dyn Peer>,
    settings: ClientSettings,
    clients: Mutex<HashMap<u64, Arc<Group>>>,
}

impl NodeGroups {
    /// Clients for groups whose replicas are among `names` (`(voter id,
    /// node id)`), calling through `peer`.
    #[must_use]
    pub fn new(
        names: Vec<(NodeId, String)>,
        peer: Arc<dyn Peer>,
        settings: ClientSettings,
    ) -> Self {
        let roster = Roster::new(names);
        let places = Arc::new(Places::new(Group::learning(
            ROOT,
            Arc::clone(&roster),
            Arc::clone(&peer),
            settings.clone(),
        )));
        Self {
            roster,
            places,
            peer,
            settings,
            clients: Mutex::new(HashMap::new()),
        }
    }

    /// The `(voter id, node id)` pairs this node knows: its configured
    /// voters and the members it learned since.
    #[must_use]
    pub fn names(&self) -> Vec<(NodeId, String)> {
        self.roster.members()
    }

    /// The nodes most likely to hold `group`, most likely first: its
    /// places in the pool (data groups), then every node the roster names.
    #[must_use]
    pub fn holders(&self, group: u64) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if group != ROOT
            && let (_, Some(pool)) = self.places.pool()
        {
            out.extend(Places::likely(&pool, group).into_iter().map(|(_, n)| n));
        }
        for (_, n) in self.roster.members() {
            if !out.contains(&n) {
                out.push(n);
            }
        }
        out
    }

    /// The link calls go over.
    #[must_use]
    pub fn peer(&self) -> Arc<dyn Peer> {
        Arc::clone(&self.peer)
    }

    fn client(&self, group: u64) -> Arc<Group> {
        let mut map = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if map.len() >= MAX_CLIENTS && !map.contains_key(&group) {
            // Only leader hints are lost: any other client is made again.
            if let Some(old) = map.keys().copied().find(|g| *g != group && *g > 2) {
                map.remove(&old);
            }
        }
        Arc::clone(map.entry(group).or_insert_with(|| {
            let client = Group::learning(
                group,
                Arc::clone(&self.roster),
                Arc::clone(&self.peer),
                self.settings.clone(),
            );
            // Group 1 sits on the roster; a data group may sit on the pool.
            Arc::new(if group == ROOT {
                client
            } else {
                client.with_places(Arc::clone(&self.places))
            })
        }))
    }

    // From now on `group` is asked only on `replicas`.
    fn narrow(&self, group: u64, replicas: &[NodeId]) {
        // A replica this node has not heard of yet: read the roster first.
        if replicas.iter().any(|r| !self.roster.knows(*r)) {
            self.roster.refresh(
                self.peer.as_ref(),
                self.settings.attempt,
                Instant::now()
                    .checked_add(self.settings.attempt)
                    .unwrap_or_else(Instant::now),
            );
        }
        // A replica the roster does not name may be a pool node.
        let mut members: Vec<(NodeId, String)> = self
            .roster
            .members()
            .into_iter()
            .filter(|(id, _)| replicas.contains(id))
            .collect();
        for r in replicas {
            if !members.iter().any(|(id, _)| id == r)
                && let Some(node) = self.places.name_of(*r)
            {
                // ALLOC: at most one entry a replica.
                members.push((*r, node));
            }
        }
        if members.is_empty() {
            return;
        }
        self.clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                group,
                Arc::new(
                    Group::new(
                        group,
                        members,
                        Arc::clone(&self.peer),
                        self.settings.clone(),
                    )
                    .with_places(Arc::clone(&self.places)),
                ),
            );
    }
}

impl Groups for NodeGroups {
    fn exchange(&self, group: u64, request: &Request) -> Option<Reply> {
        self.client(group).exchange(request)
    }

    fn draw(&self) -> Option<u64> {
        oss_blob::register::initial_generation().ok()
    }

    fn start_child(&self, parent: u64, child: u64) -> bool {
        // Every replica cuts its own child when it applies the split, so
        // there is nothing to send: the child serves once a quorum holds
        // its cut and it has a leader.
        let ask = Request::Query(Query::Range);
        if let Some(Reply::Range(state)) = self.exchange(parent, &ask)
            && let Some(p) = state.pending.as_ref().filter(|p| p.child == child)
        {
            self.narrow(child, &p.replicas);
        }
        let until = Instant::now()
            .checked_add(self.settings.attempt)
            .unwrap_or_else(Instant::now);
        while Instant::now() < until {
            if matches!(self.exchange(child, &ask), Some(Reply::Range(_))) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }
}
