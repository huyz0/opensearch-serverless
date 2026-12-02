//! What a reader does when a shard's writer changes: names to the new writer
//! the shards it has open (`internal:serverless/commit/held`), so that writer
//! pushes it their next commits, and keeps the commit each answer carries.
//!
//! A writer knows which readers have a shard open only in memory, from the
//! pushes they answered. After a crash, a restart or a move, the shard's new
//! writer knows none of them, and a reader that placement does not rank first
//! hears of no commit until it reopens the shard. A reader therefore keeps,
//! for each shard it has open, the writer it last told: the node placement
//! routes the shard's writes to, with that node's ephemeral id. A pass looks
//! at the leases the node already holds and tells each writer that is new for
//! one of its shards, in one message for all of them. A shard newly opened
//! here is told the same way.
//!
//! No request reaches the store. Nothing is sent while the writers and the
//! open shards stay as they are: a pass then compares the writers' leases
//! with the ones it last saw and looks up only shards it has not told yet.
//! A send that fails is tried again at the next pass; a writer that refuses
//! the action (a Java node) is counted as told, and the reader keeps what it
//! has, as it did before.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::BlobStore;
use oss_cluster::placement::{ROLE_INGEST, ShardKey, has_role, owner};
use oss_format::NodeLease;
use oss_transport::actions::held::{HELD_ACTION, HeldRequest, HeldResponse, MAX_HELD_SHARDS};
use oss_transport::actions::tail::ShardRef;
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::stream::{Input, Output};

use crate::departed::Departed;
use crate::push_link::Leases;
use crate::push_sender::LinkError;
use crate::search::SearchService;

/// How long a writer has to answer: its answer can carry 8 MiB of commits.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// The largest request: [`MAX_HELD_SHARDS`] shards, each with a name of at
/// most 255 characters and a uuid.
pub const MAX_REQUEST_BYTES: usize = 4 << 20;

/// The shards this node has open as a reader, and where a commit goes.
pub trait OpenShards: Send + Sync {
    /// Each open shard, with its index's uuid.
    fn open(&self) -> Vec<ShardRef>;
    /// Takes `commit`, which the shard's writer last published.
    fn take(&self, shard: &ShardRef, commit: &[u8]);
}

impl<S: BlobStore + 'static> OpenShards for SearchService<S> {
    fn open(&self) -> Vec<ShardRef> {
        let set = self.lock();
        // ALLOC: one entry an open shard, bounded by the open set.
        set.values()
            .map(|held| ShardRef {
                index_name: held.index.clone(),
                index_uuid: held.shard.meta.uuid.clone(),
                shard: i32::try_from(held.shard_no).unwrap_or(i32::MAX),
            })
            .collect()
    }

    fn take(&self, shard: &ShardRef, commit: &[u8]) {
        if let Ok(number) = u32::try_from(shard.shard) {
            self.take_push(&shard.index_name, &shard.index_uuid, number, commit);
        }
    }
}

impl<T: OpenShards + ?Sized> OpenShards for Arc<T> {
    fn open(&self) -> Vec<ShardRef> {
        (**self).open()
    }

    fn take(&self, shard: &ShardRef, commit: &[u8]) {
        (**self).take(shard, commit);
    }
}

/// How a request reaches a writer.
pub trait HeldLink: Send + Sync {
    /// Sends `request` to the node of `lease`: its answer, or `None` when the
    /// node refuses the action.
    ///
    /// # Errors
    ///
    /// [`LinkError`] when the request did not reach the node or its answer
    /// could not be read: it is sent again at the next pass.
    fn send(
        &self,
        lease: &NodeLease,
        request: &HeldRequest,
    ) -> Result<Option<HeldResponse>, LinkError>;
}

/// Which writer a shard was last told to: its node and ephemeral ids.
type Told = (String, String);

/// What the passes remember.
#[derive(Default)]
struct State {
    /// The writers' node and ephemeral ids at the last pass.
    writers: Vec<Told>,
    /// For each open shard, by index name and number, the writer told.
    told: BTreeMap<(String, i32), Told>,
}

/// Tells each shard's writer that this node has the shard open.
pub struct HeldAnnouncer<L, O, K> {
    leases: L,
    open: O,
    link: K,
    self_id: String,
    gone: Arc<Departed>,
    state: Mutex<State>,
}

impl<L: Leases, O: OpenShards, K: HeldLink> HeldAnnouncer<L, O, K> {
    /// An announcer for the node `self_id`, over `leases`, telling of what
    /// `open` holds through `link`.
    pub fn new(leases: L, open: O, link: K, self_id: &str) -> Self {
        Self {
            leases,
            open,
            link,
            // ALLOC: one id a node.
            self_id: self_id.to_owned(),
            gone: Arc::default(),
            state: Mutex::default(),
        }
    }

    /// Takes no node whose process announced it is leaving as a writer, as
    /// write routing does not.
    #[must_use]
    pub fn with_departed(mut self, gone: Arc<Departed>) -> Self {
        self.gone = gone;
        self
    }

    /// One pass: tells each writer new for a shard open here. Gives how many
    /// requests it sent.
    pub fn pass(&self) -> usize {
        let leases = self.leases.current();
        // ALLOC: the live writers, at most the fleet's leases.
        let writers: Vec<&NodeLease> = leases
            .iter()
            .filter(|l| {
                !l.revoked && has_role(l, ROLE_INGEST) && !self.gone.is(&l.node_id, &l.ephemeral_id)
            })
            .collect();
        let due = self.due(&writers);
        let mut sent = 0_usize;
        for (target, shards) in due {
            let Some(lease) = writers.iter().find(|l| l.node_id == target) else {
                continue;
            };
            for chunk in shards.chunks(MAX_HELD_SHARDS) {
                sent = sent.saturating_add(1);
                self.tell(lease, chunk);
            }
        }
        sent
    }

    /// The shards to tell, by writer: those whose writer is not the one
    /// last told.
    fn due(&self, writers: &[&NodeLease]) -> BTreeMap<String, Vec<ShardRef>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let unchanged = state.writers.len() == writers.len()
            && state
                .writers
                .iter()
                .zip(writers)
                .all(|((n, e), l)| *n == l.node_id && *e == l.ephemeral_id);
        if !unchanged {
            // ALLOC: the writers' ids, once a change of writers.
            state.writers = writers
                .iter()
                .map(|l| (l.node_id.clone(), l.ephemeral_id.clone()))
                .collect();
        }
        let open = self.open.open();
        // ALLOC: the open shards' keys, bounded by the open set.
        let keys: BTreeSet<(&str, i32)> = open
            .iter()
            .map(|s| (s.index_name.as_str(), s.shard))
            .collect();
        state
            .told
            .retain(|(index, shard), _| keys.contains(&(index.as_str(), *shard)));
        let mut due: BTreeMap<String, Vec<ShardRef>> = BTreeMap::new();
        for shard in open {
            // ALLOC: one key an open shard looked up.
            let key = (shard.index_name.clone(), shard.shard);
            if unchanged && state.told.contains_key(&key) {
                continue;
            }
            let ids = writers.iter().map(|l| l.node_id.as_str());
            let Some(id) = owner(ShardKey::new(&shard.index_name, shard.shard), ids) else {
                continue;
            };
            let Some(lease) = writers.iter().find(|l| l.node_id == id) else {
                continue;
            };
            let writer = (lease.node_id.clone(), lease.ephemeral_id.clone());
            if state.told.get(&key) == Some(&writer) {
                continue;
            }
            if id == self.self_id {
                // This node's own writer pushes to its reader directly.
                state.told.insert(key, writer);
                continue;
            }
            // A shard told to an earlier writer is due again.
            state.told.remove(&key);
            // ALLOC: one shard a writer new for it, bounded by the open set.
            due.entry(writer.0).or_default().push(shard);
        }
        due
    }

    /// Tells `lease`'s node of `shards`, keeps the commits it answers, and
    /// remembers it told them unless the send failed.
    fn tell(&self, lease: &NodeLease, shards: &[ShardRef]) {
        let request = HeldRequest {
            // ALLOC: one request a writer new for some shards.
            from: self.self_id.clone(),
            shards: shards.to_vec(),
        };
        let answer = match self.link.send(lease, &request) {
            Ok(answer) => answer,
            Err(LinkError) => return,
        };
        if let Some(answer) = answer.filter(|a| a.commits.len() == shards.len()) {
            for (shard, commit) in shards.iter().zip(&answer.commits) {
                if let Some(commit) = commit {
                    self.open.take(shard, commit);
                }
            }
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for shard in shards {
            // ALLOC: one entry an open shard, bounded by the open set.
            state.told.insert(
                (shard.index_name.clone(), shard.shard),
                (lease.node_id.clone(), lease.ephemeral_id.clone()),
            );
        }
    }
}

/// Sends the request over the transport client, signed as every forwarded
/// request is.
pub struct TransportHeldLink {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
}

impl TransportHeldLink {
    /// A link calling through `client`, signing with `auth`.
    pub fn new(client: Arc<Client>, auth: Arc<Authenticator>) -> Self {
        Self { client, auth }
    }
}

impl HeldLink for TransportHeldLink {
    fn send(
        &self,
        lease: &NodeLease,
        request: &HeldRequest,
    ) -> Result<Option<HeldResponse>, LinkError> {
        let address: SocketAddr = lease.address.parse().map_err(|_| LinkError)?;
        // ALLOC: one request message, at most MAX_REQUEST_BYTES.
        let mut message = Vec::new();
        request
            .write(&mut Output::new(&mut message, MAX_REQUEST_BYTES))
            .map_err(|_| LinkError)?;
        let mac = self
            .auth
            .sign(
                HELD_ACTION,
                &message,
                &identity(&lease.node_id, &lease.ephemeral_id),
                &[],
            )
            .ok_or(LinkError)?;
        // ALLOC: the MAC header, one entry.
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address,
            // ALLOC: one ephemeral id a call.
            ephemeral_id: Some(lease.ephemeral_id.clone()),
        };
        let call = Call {
            action: HELD_ACTION,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(SEND_TIMEOUT).ok_or(LinkError)?,
        };
        match self.client.call(&peer, call, |out| out.bytes(&message)) {
            Ok(answer) => HeldResponse::read(&mut Input::new(answer.message()))
                .map(Some)
                .map_err(|_| LinkError),
            Err(CallError::Remote(_)) => Ok(None),
            Err(_) => Err(LinkError),
        }
    }
}

#[cfg(test)]
mod tests;
