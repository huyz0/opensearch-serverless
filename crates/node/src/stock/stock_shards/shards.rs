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
use std::sync::{Arc, Mutex, PoisonError};

use oss_doc::mapping::Mapping;
use oss_stock_cluster_state::ClusterState;
use oss_stock_engine::engine::{EngineError, LocalShard};
use oss_stock_engine::seqno::UNASSIGNED_SEQ_NO;
use oss_stock_wire::shard::{Index, ShardId};
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags, DocsStats, Flag, StoreStats};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{
    BulkOperation, BulkOutcome, BulkRequest, BulkResponse, Versioned,
};
use oss_transport::exception::RemoteException;
use oss_writer::index::{Expect, GrowthGate as ShardGate, Outcome, Refused, VersionType};

use super::super::catalog::mapping::inflate;
use super::super::data_plane::{Assigned, Engine, Prepared};
use super::super::placement::UUID;
use super::super::shard_actions::{SearchAsk, Searched, refuse};
use super::primary_group::Group;
use super::recovery::Recoveries;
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
/// Why a search of a stock copy held here is refused.
pub(crate) const SEARCH_LATER: &str =
    "a search of a stock shard held by a Rust node is not served yet";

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
    node_id: String,
    /// The gate a write's new fields wait on: the cluster's mapping.
    gate: Arc<dyn GrowthGate>,
    /// By index uuid and shard: the copy.
    pub(super) slots: Mutex<HashMap<Key, Arc<Mutex<Slot>>>>,
    /// By index name and shard: the index uuid held.
    pub(super) names: Mutex<HashMap<(String, i32), String>>,
    /// The replicas' recoveries.
    pub(super) recoveries: Arc<Recoveries>,
}

pub(super) fn lock(slot: &Mutex<Slot>) -> std::sync::MutexGuard<'_, Slot> {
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
        }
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
    fn requested(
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
    fn run<T>(
        &self,
        shard: &ShardId,
        slot: &Mutex<Slot>,
        f: impl FnOnce(&mut LocalShard<'_>, Option<&mut Group>) -> Result<T, EngineError>,
    ) -> Result<T, RemoteException> {
        let mut held = lock(slot);
        let Some(answer) = held.with_group(f) else {
            return Err(refuse::not_held(shard));
        };
        answer.map_err(|e| {
            if held.with(|s| s.failure().is_some()).unwrap_or(true) {
                drop(held.shut(false));
                drop(held);
                drop(self.forget(shard));
                oss_obs::error!(
                    "a stock copy's engine failed",
                    index = shard.index.name.as_str(),
                    shard = shard.id,
                    why = e.to_string().as_str()
                );
            }
            // ALLOC: the reason, once a failed request.
            refuse::unavailable(shard, &e.to_string())
        })
    }
}

/// What a write expects: its version, or its sequence number and term.
fn expect(op: &BulkOperation<'_>) -> Expect {
    let (version, version_type) = match op.version {
        None => (Expect::default().version, VersionType::Internal),
        Some(Versioned::External(v)) => (v, VersionType::External),
        Some(Versioned::ExternalGte(v)) => (v, VersionType::ExternalGte),
    };
    Expect {
        version,
        version_type,
        if_seq_no: op.if_seq_no,
        if_primary_term: op.if_primary_term,
    }
}

/// The status of a refused document, as a hybrid shard answers it.
fn mapping_status(ty: &str) -> u16 {
    match ty {
        "illegal_state_exception" => 500,
        "extension_busy" | "circuit_breaking_exception" => 429,
        "extension_malformed" => 502,
        _ => 400,
    }
}

/// An operation that took no sequence number, failed with `status`.
fn refused(op: &BulkOperation<'_>, status: u16, reason: &str) -> BulkOutcome {
    BulkOutcome {
        // ALLOC: the id, once an operation.
        id: op.id.clone(),
        // ALLOC: the reason, once a refused operation.
        failure: Some(crate::cluster_owner::wire_reason(status, reason)),
        conflict: status == 409,
        retryable: status == 429,
        deletion: op.deletion,
        seq_no: UNASSIGNED_SEQ_NO,
        ..BulkOutcome::default()
    }
}

/// One operation of a bulk, applied on the primary.
///
/// # Errors
///
/// The engine failing, which fails the request.
fn apply(engine: &mut LocalShard<'_>, op: &BulkOperation<'_>) -> Result<BulkOutcome, EngineError> {
    let expect = expect(op);
    let routing = op.routing.as_deref();
    let written = if op.deletion {
        engine.delete(&op.id, routing, &expect)
    } else {
        engine.index(
            &op.id,
            op.source.as_bytes(),
            routing,
            op.require_absent,
            &expect,
        )
    };
    Ok(match written {
        Ok(written) => BulkOutcome {
            // ALLOC: the id, once an operation.
            id: op.id.clone(),
            deletion: op.deletion,
            found: written.outcome == Outcome::Deleted,
            seq_no: written.seq_no,
            primary_term: written.primary_term,
            version: written.version,
            created: written.outcome == Outcome::Created,
            ..BulkOutcome::default()
        },
        Err(EngineError::Refused(Refused::Conflict(why))) => refused(op, 409, &why),
        // The bare reason: a growth mark starts it, so the shard bulk
        // handler puts the update through the manager and sends again.
        Err(EngineError::Refused(Refused::Mapping(e))) => {
            refused(op, mapping_status(e.ty), &e.reason)
        }
        Err(e) => return Err(e),
    })
}

/// The mapping `state` gives `index` of `uuid`.
pub(super) fn mapping_in(
    state: &ClusterState,
    index: &str,
    uuid: &str,
) -> Result<Arc<Mapping>, String> {
    let metadata = state
        .metadata
        .indices
        .get(index)
        .filter(|m| m.settings.get(UUID).map(AsRef::<str>::as_ref) == Some(uuid))
        .ok_or_else(|| format!("[{index}] is not in the applied state"))?;
    Ok(Arc::new(match metadata.mappings.iter().next() {
        None => Mapping::default(),
        Some((_, held)) => inflate(&held.source.bytes)
            .ok()
            .and_then(|json| Mapping::from_descriptor(Some(&json)).ok())
            .ok_or_else(|| format!("the mapping of [{index}] does not read"))?,
    }))
}

impl Engine for StockShards {
    fn prepare(&self, _: &ClusterState, assigned: &Assigned) -> Prepared {
        self.prepare_replica(assigned)
    }

    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        if assigned.closed {
            return Err(CLOSED_LATER.to_owned());
        }
        if !assigned.copy.primary {
            return self.open_replica(assigned);
        }
        let from = match assigned.recovery {
            NEW => From::Empty,
            EXISTING => From::Existing,
            _ => return Err(RECOVERY_LATER.to_owned()),
        };
        let shard = &assigned.shard;
        let mapping = mapping_in(state, &shard.index.name, &shard.index.uuid)?;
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
        let gate = Arc::clone(&self.gate);
        // ALLOC: the index's name and uuid, once a copy opened.
        let (name, uuid) = (shard.index.name.clone(), shard.index.uuid.clone());
        let held: ShardGate = Arc::new(move |addition: &Mapping| gate.held(&name, &uuid, addition));
        let slot = Slot::open(
            &self.dir(shard),
            from,
            mapping,
            (assigned.copy.primary_term, &assigned.copy.allocation_id),
            held,
        )?
        .leading(state, shard);
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one entry each a copy opened.
        names.insert(
            (shard.index.name.clone(), shard.id),
            shard.index.uuid.clone(),
        );
        slots.insert(key(shard), Arc::new(Mutex::new(slot)));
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

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        let uuid = request.index_uuid.as_deref();
        let (shard, slot) = self.requested(&request.index, uuid, request.shard)?;
        let outcomes = self.run(&shard, &slot, |engine, group| {
            engine.begin_group();
            // ALLOC: one outcome an operation of the request.
            let outcomes = request
                .operations
                .iter()
                .map(|op| apply(engine, op))
                .collect::<Result<Vec<BulkOutcome>, EngineError>>()?;
            // Bounded by every in-sync copy, this one at what it processed.
            let processed = engine.processed_checkpoint();
            engine.set_global_checkpoint(group.map_or(processed, |g| g.advance(processed)));
            engine.sync()?;
            if request.refresh {
                engine.refresh()?;
            }
            Ok(outcomes)
        })?;
        Ok(BulkResponse {
            // ALLOC: the node id, once a request.
            owner_node_id: self.node_id.clone(),
            outcomes,
            refreshed: request.refresh,
        })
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
        // ALLOC: the refusal's words, once a refused search.
        Err(refuse::unsupported(format!(
            "{SEARCH_LATER}: [{}][{}]",
            ask.shard.index.name, ask.shard.id
        )))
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
