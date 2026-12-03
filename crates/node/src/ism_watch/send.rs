//! The owner's side of the count watch: for each managed index it owns whose
//! state waits on a document count, tells each shard's writer the count at
//! which to report (`internal:serverless/ism/watch`), on entering the state
//! and again every [`REMIND_MS`] while it waits.
//!
//! The index's uuid and shard count are read from its descriptor once, on
//! entering the state: one request an index entering a count state, none
//! while it waits. A watch that did not arrive is sent again for that shard
//! alone after [`RETRY_MS`]; a writer restarted or a shard moved costs at
//! most one period of delay.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use oss_cluster::placement::{ShardKey, owner};
use oss_format::NodeLease;
use oss_transport::actions::watch::{WatchRequest, WatchResponse};

use crate::push_sender::LinkError;

/// How long a watch stands before the owner tells the writers again, in
/// milliseconds. The writer's expiry is three of these.
pub const REMIND_MS: u64 = 5 * 60 * 1000;

/// How long the owner waits before telling a shard's writer again after a
/// watch that did not arrive, in milliseconds. Only the shards that were
/// lost are sent again, and a send costs no S3 request.
pub const RETRY_MS: u64 = 30 * 1000;

/// The indices this node owns whose state waits on a count.
pub trait Waits: Send + Sync {
    /// Each such index with the count it waits on.
    fn waiting(&self) -> Vec<(String, u64)>;
}

/// An index's identity and size.
pub trait Shapes: Send + Sync {
    /// The uuid and the shard count of `index`; `None` for an index that is
    /// gone or whose shards cannot be watched (a bucketed index).
    ///
    /// # Errors
    ///
    /// The reason the descriptor could not be read.
    fn shape(&self, index: &str) -> Result<Option<(String, u32)>, String>;
}

/// Sends a watch to another node.
pub trait WatchLink: Send + Sync {
    /// The writer's answer; `None` when the node does not know the action.
    ///
    /// # Errors
    ///
    /// The watch did not reach the node.
    fn send(
        &self,
        lease: &NodeLease,
        request: &WatchRequest,
    ) -> Result<Option<WatchResponse>, LinkError>;
}

/// The writer on this node.
pub trait LocalWatch: Send + Sync {
    /// Tells this node's writer; whether it keeps the watch.
    fn watch(&self, request: &WatchRequest) -> bool;
}

/// What a [`Watcher`] works with.
pub struct Parts {
    /// The waiting indices.
    pub waits: Arc<dyn Waits>,
    /// Their shapes.
    pub shapes: Arc<dyn Shapes>,
    /// How a watch reaches another node.
    pub link: Arc<dyn WatchLink>,
    /// This node's writer.
    pub local: Arc<dyn LocalWatch>,
    /// This node's id.
    pub self_id: String,
}

struct Told {
    uuid: String,
    shards: u32,
    wanted: u64,
    at_ms: u64,
    /// The shards whose last watch did not arrive.
    lost: Vec<u32>,
}

/// Tells the writers of the waiting indices this node owns.
pub struct Watcher {
    parts: Parts,
    told: Mutex<HashMap<String, Told>>,
}

impl Watcher {
    /// A watcher over `parts`.
    #[must_use]
    pub fn new(parts: Parts) -> Self {
        Self {
            parts,
            told: Mutex::new(HashMap::new()),
        }
    }

    /// Tells the writers of each index that entered a count state, whose
    /// count changed or whose watch is due again; how many watches were
    /// sent. `leases` are the nodes this node knows of.
    pub fn pass(&self, now_ms: u64, leases: &[NodeLease]) -> usize {
        let waiting = self.parts.waits.waiting();
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        let names: std::collections::HashSet<&str> =
            waiting.iter().map(|(w, _)| w.as_str()).collect();
        told.retain(|index, _| names.contains(index.as_str()));
        let mut sent = 0usize;
        for (index, wanted) in waiting {
            let entry = match told.get_mut(&index) {
                Some(entry) => entry,
                None => {
                    // One read on entering the state.
                    let (uuid, shards) = match self.parts.shapes.shape(&index) {
                        Ok(Some(shape)) => shape,
                        // Gone or unwatchable: kept without a watch, and not read
                        // again while it waits.
                        Ok(None) => (String::new(), 0),
                        // Asked again at the next pass.
                        Err(_) => continue,
                    };
                    // ALLOC: one entry an index waiting on a count.
                    told.entry(index.clone()).or_insert(Told {
                        uuid,
                        shards,
                        wanted: u64::MAX,
                        at_ms: now_ms,
                        lost: Vec::new(),
                    })
                }
            };
            let fresh = entry.wanted == u64::MAX;
            let due =
                fresh || entry.wanted != wanted || now_ms.saturating_sub(entry.at_ms) >= REMIND_MS;
            let retry =
                !due && !entry.lost.is_empty() && now_ms.saturating_sub(entry.at_ms) >= RETRY_MS;
            if !due && !retry {
                continue;
            }
            if entry.shards == 0 {
                entry.wanted = wanted;
                entry.at_ms = now_ms;
                continue;
            }
            // A full pass tells every shard; a retry only those that were lost.
            // ALLOC: at most one number a shard of an index waiting on a count.
            let shards: Vec<u32> = if due {
                (0..entry.shards).collect()
            } else {
                std::mem::take(&mut entry.lost)
            };
            entry.wanted = wanted;
            entry.at_ms = now_ms;
            entry.lost.clear();
            let threshold = wanted.div_ceil(u64::from(entry.shards)).max(1);
            for shard in shards {
                let request = WatchRequest {
                    index: index.clone(),
                    uuid: entry.uuid.clone(),
                    shard: i32::try_from(shard).unwrap_or(i32::MAX),
                    threshold,
                };
                if self.tell(&request, leases) {
                    sent = sent.saturating_add(1);
                } else {
                    entry.lost.push(shard);
                }
            }
        }
        sent
    }

    fn tell(&self, request: &WatchRequest, leases: &[NodeLease]) -> bool {
        let key = ShardKey::new(&request.index, request.shard);
        let ids = leases
            .iter()
            .filter(|l| crate::cluster_owner::live_writer(l))
            .map(|l| l.node_id.as_str());
        let Some(writer) = owner(key, ids) else {
            return false;
        };
        if writer == self.parts.self_id {
            self.parts.local.watch(request);
            return true;
        }
        let Some(lease) = leases.iter().find(|l| l.node_id == writer) else {
            return false;
        };
        self.parts.link.send(lease, request).is_ok()
    }
}

#[cfg(test)]
#[path = "send_tests.rs"]
mod tests;
