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
use oss_state::ranges::Groups;
use oss_state::store::Exchange;
use oss_state::wire::Request;

use super::client::{ClientSettings, Group};
use super::link::Peer;
use super::roster::Roster;

/// Clients kept, one a group; the groups a node holds are far fewer.
const MAX_CLIENTS: usize = 256;

/// Groups reached over the transport.
pub struct NodeGroups {
    roster: Arc<Roster>,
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
        Self {
            roster: Roster::new(names),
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

    fn client(&self, group: u64) -> Arc<Group> {
        let mut map = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if map.len() >= MAX_CLIENTS && !map.contains_key(&group) {
            // Only leader hints are lost: any other client is made again.
            if let Some(old) = map.keys().copied().find(|g| *g != group && *g > 2) {
                map.remove(&old);
            }
        }
        Arc::clone(map.entry(group).or_insert_with(|| {
            Arc::new(Group::learning(
                group,
                Arc::clone(&self.roster),
                Arc::clone(&self.peer),
                self.settings.clone(),
            ))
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
        let members: Vec<(NodeId, String)> = self
            .roster
            .members()
            .into_iter()
            .filter(|(id, _)| replicas.contains(id))
            .collect();
        if members.is_empty() {
            return;
        }
        self.clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                group,
                Arc::new(Group::new(
                    group,
                    members,
                    Arc::clone(&self.peer),
                    self.settings.clone(),
                )),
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
