//! What the data plane's tests run on: recorded 3.10.0 states with copies
//! placed on the member, a scripted engine and a recording manager.

use std::path::Path;
use std::sync::{Arc, Mutex};

use oss_stock_cluster_state::routing::IndexShardRoutingTable;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{AllocationId, ShardRouting, state};
use oss_stock_cluster_state::{ClusterState, WireCtx};
use oss_stock_wire::shard::ShardId;
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_transport::node::DiscoveryNode;
use oss_transport::version::WireVersion;

use super::engine::{Engine, Prepared};
use super::plan::Assigned;
use super::report::Reporter;

/// The index the recorded state holds.
pub(crate) const INDEX: &str = "logs";

/// `state` at `version` with `logs` gone from its metadata and routing
/// table, and a tombstone for its uuid when `tombstone`: the state that
/// deleted it, or one that merely lacks it.
pub(crate) fn without_logs(mut state: ClusterState, version: i64, tombstone: bool) -> ClusterState {
    use oss_stock_cluster_state::customs::common::Index;
    use oss_stock_cluster_state::customs::graveyard::{Graveyard, Tombstone};
    use oss_stock_cluster_state::customs::value::Value;
    let index = state.metadata.indices.get(INDEX).unwrap();
    let uuid = index.settings.get("index.uuid").unwrap().to_owned();
    state.version = version;
    state.metadata.indices.remove(INDEX);
    state.routing_table.indices.remove(INDEX);
    if tombstone {
        let graveyard = Graveyard {
            tombstones: vec![Tombstone {
                index: Index {
                    name: INDEX.to_owned(),
                    uuid,
                },
                delete_date_millis: 1,
            }],
        };
        state
            .metadata
            .customs
            .insert(Graveyard::NAME.to_owned(), Box::new(graveyard));
    } else {
        state.metadata.customs.remove(Graveyard::NAME);
    }
    state
}

/// One copy of `logs` placed on the local node: shard, primary, routing
/// state, allocation id.
pub(crate) type Placed<'a> = (i32, bool, u8, &'a str);

#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
fn recorded() -> ClusterState {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../stock-cluster-state/tests/fixtures/3.10.0/single-node/state-15.bin");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let customs = oss_stock_cluster_state::customs::registry();
    ClusterState::from_bytes(&bytes, &WireCtx::new(WireVersion::SHELL, &customs).unwrap()).unwrap()
}

/// The recorded single-node state holding `logs`, at `version`, with the
/// node `local` beside the Java manager and `placed` copies of `logs` on
/// it: each shard named replaces its recorded copies.
pub(crate) fn test_state(version: i64, local: &str, placed: &[Placed<'_>]) -> ClusterState {
    let mut state = recorded();
    state.version = version;
    let manager = state.nodes.cluster_manager.clone().unwrap();
    let mut node = state.nodes.nodes.get(&manager).unwrap().clone();
    node.id = local.to_owned();
    node.name = local.to_owned();
    node.ephemeral_id = format!("{local}-ephemeral");
    state.nodes.nodes.insert(local.to_owned(), node);
    let mut shards: Vec<i32> = placed.iter().map(|p| p.0).collect();
    shards.dedup();
    let mut index = oss_stock_cluster_state::routing::IndexRoutingTable::clone(
        state.routing_table.indices.get(INDEX).unwrap(),
    );
    for shard in shards {
        let copies = placed
            .iter()
            .filter(|p| p.0 == shard)
            .map(|&(_, primary, at, id)| routing(local, primary, at, id))
            .collect();
        index.shards.insert(
            shard,
            IndexShardRoutingTable {
                shard_id: shard,
                shards: copies,
            },
        );
    }
    state
        .routing_table
        .indices
        .insert_shared(INDEX.to_owned(), index);
    // The recording ends with `index.blocks.write` on `logs` (block 8):
    // lifted, as the tests write to it, and a member refuses writes under
    // it.
    if let Some(set) = state.blocks.indices.remove(INDEX) {
        let kept: Vec<_> = set
            .as_slice()
            .iter()
            .filter(|b| b.id != 8)
            .cloned()
            .collect();
        if !kept.is_empty() {
            let kept = oss_stock_cluster_state::map::Set::from_vec(kept);
            state.blocks.indices.insert(INDEX.to_owned(), kept);
        }
    }
    state
}

pub(crate) fn routing(local: &str, primary: bool, at: u8, id: &str) -> ShardRouting {
    let initializing = at == state::INITIALIZING;
    ShardRouting {
        current_node_id: Some(local.to_owned()),
        relocating_node_id: None,
        primary,
        search_only: false,
        state: at,
        recovery_source: initializing.then_some(if primary {
            RecoverySource::EmptyStore
        } else {
            RecoverySource::Peer
        }),
        unassigned_info: None,
        allocation_id: Some(AllocationId {
            id: id.to_owned(),
            relocation_id: None,
            split_child_ids: None,
            parent_id: None,
        }),
        expected_shard_size: initializing.then_some(0),
    }
}

/// An engine that opens what it is told to and records each call.
#[derive(Default)]
pub(crate) struct Scripted {
    pub(crate) refuse: Mutex<Option<String>>,
    pub(crate) calls: Mutex<Vec<String>>,
    /// What [`Engine::writes`] answers.
    pub(crate) writes: Mutex<Option<bool>>,
    /// What [`Engine::prepare`] answers; ready when unset.
    pub(crate) prepared: Mutex<Option<Prepared>>,
    /// What [`Engine::lost`] answers next, taken.
    pub(crate) lost: Mutex<Vec<super::Lost>>,
}

impl Scripted {
    fn log(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
}

impl Engine for Scripted {
    fn lost(&self) -> Vec<super::Lost> {
        std::mem::take(&mut *self.lost.lock().unwrap())
    }

    fn prepare(&self, _: &ClusterState, _: &Assigned) -> Prepared {
        self.prepared
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(Prepared::Ready)
    }

    fn open(&self, _: &ClusterState, a: &Assigned) -> Result<(), String> {
        self.log(format!(
            "open {} {} {}",
            a.shard.id, a.copy.primary, a.copy.allocation_id
        ));
        self.refuse.lock().unwrap().clone().map_or(Ok(()), Err)
    }

    fn promote(&self, _: &ClusterState, a: &Assigned) -> Result<(), String> {
        self.log(format!("promote {} {}", a.shard.id, a.copy.allocation_id));
        self.refuse.lock().unwrap().clone().map_or(Ok(()), Err)
    }

    fn close(&self, shard: &ShardId) {
        self.log(format!("close {}", shard.id));
    }

    fn drop_deleted(&self, shard: &ShardId) {
        self.log(format!("drop {}", shard.id));
    }

    fn forget_deleted(&self, _: &ClusterState) {}

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        self.log(format!("refresh {}", shard.id));
        Ok(())
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &oss_stock_wire::stats::CommonStatsFlags,
    ) -> Result<oss_stock_wire::stats::CommonStats, RemoteException> {
        self.log(format!("stats {}", shard.id));
        Ok(oss_stock_wire::stats::CommonStats::for_flags(flags))
    }

    fn writes(&self, _: &ShardId) -> Option<bool> {
        *self.writes.lock().unwrap()
    }

    fn bulk(&self, _: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        Err(RemoteException::default())
    }

    fn get(&self, _: &GetRequest) -> Result<GetResponse, RemoteException> {
        Err(RemoteException::default())
    }

    fn search(
        &self,
        _: &super::super::shard_actions::SearchAsk<'_>,
    ) -> Result<Arc<dyn super::super::shard_actions::Searched>, RemoteException> {
        Err(RemoteException::default())
    }
}

/// A reporter that records each report, failing while told to.
#[derive(Default)]
pub(crate) struct Recorder {
    pub(crate) down: Mutex<bool>,
    pub(crate) sent: Mutex<Vec<(String, &'static str, Vec<u8>)>>,
}

impl Reporter for Recorder {
    fn send(
        &self,
        to: &DiscoveryNode,
        action: &'static str,
        body: &[u8],
        _: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        if *self.down.lock().unwrap() {
            return Err("connection refused".to_owned());
        }
        self.sent
            .lock()
            .unwrap()
            .push((to.id.clone(), action, body.to_vec()));
        Ok(())
    }
}

impl Recorder {
    pub(crate) fn take(&self) -> Vec<(String, &'static str, Vec<u8>)> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }
}
