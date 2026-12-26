//! The writer's head opener on a stock member: it opens only the primaries
//! assigned here, so a write or read that names any other shard (a
//! replica's, or one closed while the request was in flight) never takes
//! its head.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::ShardId;
use oss_writer::bulk::IndexInfo;

use crate::writer::{HeadOpener, OpenRefused, ShardOpener, WriterRole};

/// The primaries this member was assigned, by (index name, shard), with
/// the index UUID: the only shards its writer may take a head for. A write
/// or read that names any other shard (a replica's, or one closed while
/// the request was in flight) never opens it.
pub(super) type Primaries = Arc<Mutex<BTreeMap<(String, u32), String>>>;

/// The head opener, opening only the primaries assigned here.
pub(super) struct Gated {
    pub(super) inner: HeadOpener,
    pub(super) primaries: Primaries,
}

impl ShardOpener for Gated {
    fn open(&self, role: &WriterRole, index: &IndexInfo, shard: u32) -> Result<(), OpenRefused> {
        let assigned = lock(&self.primaries)
            .get(&(index.name.clone(), shard))
            .is_some_and(|uuid| *uuid == index.uuid);
        if !assigned {
            return Err(OpenRefused::from(format!(
                "shard [{}][{shard}] is not a primary assigned to this node",
                index.name
            )));
        }
        self.inner.open(role, index, shard)
    }

    fn give_back(&self, index: &str, uuid: &str, shard: u32, term: i64) -> bool {
        self.inner.give_back(index, uuid, shard, term)
    }

    fn ephemeral_id(&self) -> Option<&str> {
        self.inner.ephemeral_id()
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the member named `name` is a node of `state`: a head's holder is
/// named by its member's `node.name`.
pub(super) fn listed(state: &ClusterState, name: &str) -> bool {
    state.nodes.nodes.iter().any(|(_, node)| node.name == name)
}

/// The shard number of `shard`.
pub(super) fn shard_number(shard: &ShardId) -> Result<u32, String> {
    u32::try_from(shard.id).map_err(|_| format!("shard number {} is negative", shard.id))
}
