//! The engine of the stock shard copies this member holds on the local
//! disk, written and read through `oss-stock-engine`'s `LocalShard`.
//!
//! A primary is opened from an empty store or from its own files; a
//! replica recovers from its primary ([`super::recovery`]) before it opens.
//! A copy of a closed index, a primary recovering from a peer, a snapshot
//! or other shards, are failed by name; a replica is promoted
//! ([`super::promotion`]). As
//! the only copy, a primary's global checkpoint follows its local
//! checkpoint, and each bulk syncs the translog before it answers, as
//! `index.translog.durability: request` does. A write's new
//! fields wait for the cluster's mapping, as on a hybrid shard. A copy
//! whose engine fails is no longer held: requests are refused as
//! unavailable.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use oss_mem::MemoryBudget;
use oss_stock_cluster_state::ClusterState;
use oss_stock_engine::engine::{EngineError, LocalShard};

use oss_stock_engine::seqno::UNASSIGNED_SEQ_NO;
use oss_stock_wire::shard::{Index, ShardId};
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags, DocsStats, Flag, StoreStats};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
pub(super) use oss_writer::index::GrowthGate as ShardGate;

use super::super::data_plane::{Assigned, Engine, Lost, Prepared};
use super::super::shard_actions::{SearchAsk, Searched, refuse};
use super::primary_group::Group;
use super::recovery::Recoveries;
use super::schema::schema_in;
use super::slot::{From, Slot};
use crate::writer::GrowthGate;

/// Why a replica that did not finish its recovery is not opened.
pub(crate) const NOT_RECOVERED: &str = "the replica's recovery has not finished";
/// Why a copy of a closed index is failed here.
pub(crate) const CLOSED_LATER: &str =
    "a Rust node does not hold a copy of a closed stock index yet";
/// Why a copy recovering from anything but a store is failed here.
pub(crate) const RECOVERY_LATER: &str =
    "a Rust node opens a stock primary from an empty store or its own files only";

/// The words a started report uses for an empty and an existing store.
const NEW: &str = "new shard recovery";
const EXISTING: &str = "existing store recovery";
/// The words a started report uses for a peer recovery.
pub(super) const PEER: &str = "peer recovery";

/// The key a copy is held under: the index uuid and the shard number.
pub(super) type Key = (String, i32);

pub(super) fn key(shard: &ShardId) -> Key {
    // ALLOC: one key a lookup, a uuid long.
    (shard.index.uuid.clone(), shard.id)
}

/// The stock shard copies held here.
pub(crate) struct StockShards {
    /// `stock/` under the member's local copy directory.
    pub(super) root: PathBuf,
    /// The node this member is, named in answers.
    pub(super) node_id: String,
    /// The gate a write's new fields wait on: the cluster's mapping.
    pub(super) gate: Arc<dyn GrowthGate>,
    /// By index uuid and shard: the copy.
    pub(super) slots: Mutex<HashMap<Key, Arc<Mutex<Slot>>>>,
    /// By index name and shard: the index uuid held.
    pub(super) names: Mutex<HashMap<(String, i32), String>>,
    /// The replicas' recoveries.
    pub(super) recoveries: Arc<Recoveries>,
    /// The query pool a search's hits are held in.
    pub(super) budget: std::sync::RwLock<MemoryBudget>,
    /// The copies let go because they failed while open, one entry a copy,
    /// since the data plane last took them.
    pub(super) lost: Mutex<Vec<Lost>>,
    /// How the copies merge their small segments; `None` never merges.
    pub(super) merging: Option<super::StockMerging>,
}

/// Locks `slot` once no bulk builds a segment for it: whatever holds a
/// copy may commit or shut it, which waits for the segment in flight.
pub(super) fn lock(slot: &Mutex<Slot>) -> MutexGuard<'_, Slot> {
    loop {
        let held = lock_now(slot);
        if !held.building.is_busy() {
            return held;
        }
        let building = Arc::clone(&held.building);
        drop(held);
        building.wait(true);
    }
}

/// Locks `slot` even while a bulk builds a segment for it: only a bulk
/// that neither commits nor shuts the copy, or the build publishing.
pub(super) fn lock_now(slot: &Mutex<Slot>) -> MutexGuard<'_, Slot> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

impl StockShards {
    /// The copies under `root`, none open yet; a write's new fields wait on
    /// `gate`.
    pub(crate) fn new(
        root: PathBuf,
        node_id: String,
        gate: Arc<dyn GrowthGate>,
        recoveries: Arc<Recoveries>,
    ) -> Self {
        Self {
            root,
            node_id,
            gate,
            slots: Mutex::default(),
            names: Mutex::default(),
            recoveries,
            budget: std::sync::RwLock::new(super::search::query_budget(super::search::QUERY_BYTES)),
            lost: Mutex::default(),
            merging: None,
        }
    }

    /// Merges every stock copy through the writer role's gate, under its
    /// settings, from now on: one merge at a time on the member, in its
    /// budget.
    pub(crate) fn share_merging(
        &self,
        shared: (
            oss_writer::index::MergeSettings,
            Arc<dyn oss_writer::index::MergeGate>,
        ),
    ) {
        if let Some(merging) = &self.merging {
            merging.share(shared);
        }
    }

    /// These copies, merging their small segments under `merging`.
    #[must_use]
    pub(crate) fn merging(mut self, merging: Option<super::StockMerging>) -> Self {
        self.merging = merging;
        self
    }

    pub(super) fn dir(&self, shard: &ShardId) -> PathBuf {
        self.root.join(&shard.index.uuid).join(shard.id.to_string())
    }

    /// The copy of `shard` held here.
    pub(crate) fn slot(&self, shard: &ShardId) -> Option<Arc<Mutex<Slot>>> {
        let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots.get(&key(shard)).cloned()
    }

    /// The shard id of `index`'s `shard` held here, checked against `uuid`
    /// when the sender names it, and its copy.
    pub(crate) fn named(
        &self,
        index: &str,
        uuid: Option<&str>,
        shard: i32,
    ) -> Option<(ShardId, Arc<Mutex<Slot>>)> {
        let held = {
            let names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
            // ALLOC: one key a lookup.
            names.get(&(index.to_owned(), shard)).cloned()?
        };
        if uuid.is_some_and(|u| u != held) {
            return None;
        }
        let id = ShardId {
            index: Index {
                // ALLOC: the request's shard id, once a request.
                name: index.to_owned(),
                uuid: held,
            },
            id: shard,
        };
        Some((id.clone(), self.slot(&id)?))
    }

    pub(super) fn forget(&self, shard: &ShardId) -> Option<Arc<Mutex<Slot>>> {
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = slots.remove(&key(shard))?;
        // ALLOC: one key a copy closed.
        let name = (shard.index.name.clone(), shard.id);
        if names.get(&name) == Some(&shard.index.uuid) {
            names.remove(&name);
        }
        Some(slot)
    }

    /// The copy of the request's shard, or the refusal a coordinator retries.
    pub(super) fn requested(
        &self,
        index: &str,
        uuid: Option<&str>,
        shard: i32,
    ) -> Result<(ShardId, Arc<Mutex<Slot>>), RemoteException> {
        self.named(index, uuid, shard)
            .ok_or_else(|| refuse::not_held_named(index, uuid, shard))
    }

    /// Runs `f` over `shard`'s engine. A copy shut meanwhile is not held;
    /// an engine that fails is shut and no longer held, and the request is
    /// refused as unavailable.
    pub(super) fn run<T>(
        &self,
        shard: &ShardId,
        slot: &Arc<Mutex<Slot>>,
        f: impl FnOnce(&mut LocalShard<'_>, Option<&mut Group>) -> Result<T, EngineError>,
    ) -> Result<T, RemoteException> {
        self.run_held(shard, slot, lock(slot), f)
    }

    /// [`Self::run`] over a copy `held` already locked.
    pub(super) fn run_held<'s, T>(
        &self,
        shard: &ShardId,
        slot: &'s Arc<Mutex<Slot>>,
        mut held: MutexGuard<'s, Slot>,
        f: impl FnOnce(&mut LocalShard<'_>, Option<&mut Group>) -> Result<T, EngineError>,
    ) -> Result<T, RemoteException> {
        let Some(answer) = held.with_group(f) else {
            return Err(refuse::not_held(shard));
        };
        answer.map_err(|e| self.failed(shard, (slot, held), &e))
    }

    /// The refusal for an engine call that failed with `e`; a copy whose
    /// engine failed is let go and reported lost.
    pub(super) fn failed<'s>(
        &self,
        shard: &ShardId,
        (slot, mut held): (&'s Arc<Mutex<Slot>>, MutexGuard<'s, Slot>),
        e: &EngineError,
    ) -> RemoteException {
        if held.with(|s| s.failure().is_some()).unwrap_or(false) {
            self.lose((shard, slot), held, &e.to_string());
        }
        refuse::unavailable(shard, &e.to_string())
    }
}

impl Engine for StockShards {
    fn prepare(&self, _: &ClusterState, assigned: &Assigned) -> Prepared {
        self.prepare_replica(assigned)
    }

    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        if assigned.closed {
            return Err(CLOSED_LATER.to_owned());
        }
        if !assigned.copy.primary || assigned.relocation_target {
            return self.open_replica(assigned);
        }
        let from = match assigned.recovery {
            NEW => From::Empty,
            EXISTING => From::Existing,
            _ => return Err(RECOVERY_LATER.to_owned()),
        };
        let shard = &assigned.shard;
        if let Some(held) = self.slot(shard) {
            // A copy reopened under the same allocation id is the one held,
            // unless its engine failed.
            let same = {
                let mut held = lock(&held);
                held.allocation_id == assigned.copy.allocation_id
                    && held.with(|s| s.failure().is_none()) == Some(true)
            };
            if same {
                return Ok(());
            }
            self.close(shard);
        }
        let names = (shard.index.name.as_str(), shard.index.uuid.as_str());
        let schema = schema_in(state, names, self.merging.as_ref())?;
        let held = self.growth_gate(shard);
        let mut slot = Slot::open(
            &self.dir(shard),
            from,
            schema,
            (assigned.copy.primary_term, &assigned.copy.allocation_id),
            held,
        )?
        .leading(state, shard);
        if let Err(why) = self.persist(shard, (&assigned.copy.allocation_id, true)) {
            drop(slot.shut(false));
            return Err(why);
        }
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one entry each a copy opened.
        names.insert(
            (shard.index.name.clone(), shard.id),
            shard.index.uuid.clone(),
        );
        let slot = Arc::new(Mutex::new(slot));
        lock_now(&slot).merges.adopt(&slot);
        slots.insert(key(shard), slot);
        Ok(())
    }

    fn promote(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        // The resync runs here; the member's engine runs it on a thread.
        let resync = super::promotion::promote(self, state, assigned)?;
        if let Some(r) = resync {
            r.run(self);
        }
        Ok(())
    }

    fn close(&self, shard: &ShardId) {
        let Some(slot) = self.forget(shard) else {
            return;
        };
        // Whatever the flush leaves, the translog replays on the next open.
        if let Err(e) = lock(&slot).shut(true) {
            oss_obs::warn!(
                "a stock copy closed without a flush",
                index = shard.index.name.as_str(),
                shard = shard.id,
                error = e.to_string().as_str()
            );
        }
    }

    fn drop_deleted(&self, shard: &ShardId) {
        if let Some(slot) = self.forget(shard) {
            drop(lock(&slot).shut(false));
        }
        let dir = self.dir(shard);
        if dir.exists()
            && let Err(e) = std::fs::remove_dir_all(&dir)
        {
            oss_obs::warn!(
                "a deleted stock copy's files stay",
                path = dir.display().to_string().as_str(),
                error = e.to_string().as_str()
            );
        }
    }

    fn forget_deleted(&self, _: &ClusterState) {}

    fn tidy(&self) {
        self.tidy_recoveries();
    }

    fn lost(&self) -> Vec<Lost> {
        self.take_lost()
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.bulk_copy(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        let uuid = request.index_uuid.as_deref();
        let (shard, slot) = self.requested(&request.index, uuid, request.shard)?;
        let fetched = self.run(&shard, &slot, |engine, _| {
            engine.get(&request.id, request.realtime)
        })?;
        Ok(match fetched {
            Some(doc) => GetResponse {
                // ALLOC: the node id and the document, once a read.
                owner_node_id: self.node_id.clone(),
                id: request.id.clone(),
                found: true,
                source: Some(String::from_utf8_lossy(&doc.source).into_owned()),
                seq_no: doc.seq_no,
                primary_term: doc.primary_term,
                version: doc.version,
                routing: doc.routing,
            },
            None => GetResponse {
                // ALLOC: as above.
                owner_node_id: self.node_id.clone(),
                id: request.id.clone(),
                seq_no: UNASSIGNED_SEQ_NO,
                version: -1,
                ..GetResponse::default()
            },
        })
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.search_copy(ask)
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        let slot = self.slot(shard).ok_or_else(|| refuse::not_held(shard))?;
        self.run(shard, &slot, |engine, _| engine.refresh())
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        let slot = self.slot(shard).ok_or_else(|| refuse::not_held(shard))?;
        let (docs, bytes) = {
            let mut held = lock(&slot);
            (held.with(|s| s.shard().live_docs()).flatten(), held.bytes())
        };
        let mut stats = CommonStats::for_flags(flags);
        if flags.has(Flag::Docs) {
            stats.docs = docs.and_then(|count| {
                Some(DocsStats {
                    count: i64::try_from(count).ok()?,
                    deleted: 0,
                    total_size_in_bytes: i64::try_from(bytes).ok()?,
                })
            });
        }
        if flags.has(Flag::Store) {
            stats.store = Some(StoreStats {
                size_in_bytes: i64::try_from(bytes).unwrap_or(i64::MAX),
                reserved_size: -1,
            });
        }
        Ok(stats)
    }
}
