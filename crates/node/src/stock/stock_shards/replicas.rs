//! The replica side of [`StockShards`]: a replica that recovers from its
//! peer is started, waited for and opened here, and a recovery given up is
//! let go.

use std::sync::{Arc, Mutex, PoisonError};

use oss_stock_wire::shard::{Index, ShardId};

use oss_doc::mapping::Mapping;

use super::super::data_plane::{Assigned, Engine, Prepared, deleted};
use super::recovery::{Job, Outcome as Recovered, Recovering};
use super::shards::{Key, NOT_RECOVERED, PEER, ShardGate, StockShards, key, lock};
use super::slot::Slot;

/// Why a primary's relocation target recovered with no primary context
/// handed to it is not opened.
const NOT_HANDED_OFF: &str = "the relocation source did not hand off its primary context";

impl StockShards {
    /// The gate a primary of `shard` holds a write's new fields at until
    /// the cluster's mapping has them.
    pub(super) fn growth_gate(&self, shard: &ShardId) -> ShardGate {
        let gate = Arc::clone(&self.gate);
        // ALLOC: the index's name and uuid, once a primary opened.
        let (name, uuid) = (shard.index.name.clone(), shard.index.uuid.clone());
        Arc::new(move |addition: &Mapping| gate.held(&name, &uuid, addition))
    }

    /// Forgets `shard`'s copy if it is still `slot`.
    pub(super) fn forget_if(&self, shard: &ShardId, slot: &Arc<Mutex<Slot>>) {
        let same = {
            let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            slots
                .get(&key(shard))
                .is_some_and(|held| Arc::ptr_eq(held, slot))
        };
        if same {
            drop(self.forget(shard));
        }
    }

    /// Starts the recovery of the replica `assigned`.
    pub(super) fn recover(&self, assigned: &Assigned) -> Prepared {
        let shard = &assigned.shard;
        let copy = &assigned.copy;
        if let Err(why) = self.persist(shard, (&copy.allocation_id, copy.primary)) {
            return Prepared::Failed(why);
        }
        // ALLOC: one slot a replica recovered.
        let slot = Arc::new(Mutex::new(Slot::recovering(
            &self.dir(shard),
            &assigned.copy.allocation_id,
        )));
        lock(&slot).job = Some(Job::new(0));
        lock(&slot).merges.adopt(&slot);
        {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            // ALLOC: one entry a replica recovered.
            slots.insert(key(shard), Arc::clone(&slot));
        }
        let copy = Recovering {
            // ALLOC: the copy, once a recovery.
            shard: shard.clone(),
            // ALLOC: as above.
            allocation_id: assigned.copy.allocation_id.clone(),
            primary_term: assigned.copy.primary_term,
            primary_relocation: assigned.copy.primary && assigned.relocation_target,
        };
        match self.recoveries.spawn(copy, Arc::clone(&slot)) {
            Ok(()) => Prepared::Pending,
            Err(e) => {
                self.forget_if(shard, &slot);
                // ALLOC: one reason a recovery that did not start.
                Prepared::Failed(format!("the recovery did not start: {e}"))
            }
        }
    }

    /// Opens the replica `assigned` its recovery filled, or a primary's
    /// relocation target, which must have been handed the primary context.
    pub(super) fn open_replica(&self, assigned: &Assigned) -> Result<(), String> {
        let shard = &assigned.shard;
        let slot = self.slot(shard).ok_or_else(|| NOT_RECOVERED.to_owned())?;
        {
            let mut held = lock(&slot);
            let done = matches!(
                held.job.as_ref().map(|j| &j.outcome),
                Some(Recovered::Done) | None
            );
            if held.allocation_id != assigned.copy.allocation_id || !done || !held.is_open() {
                return Err(NOT_RECOVERED.to_owned());
            }
            if assigned.copy.primary {
                if held.group.is_none() {
                    return Err(NOT_HANDED_OFF.to_owned());
                }
                // The relocated primary grows its mapping only as the
                // cluster's does, as any primary opened here.
                let gate = self.growth_gate(shard);
                held.with(|engine| engine.set_growth_gate(gate));
            }
            held.job = None;
        }
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one entry a copy opened.
        names.insert(
            (shard.index.name.clone(), shard.id),
            shard.index.uuid.clone(),
        );
        Ok(())
    }

    /// Readies a replica that recovers from its peer: its recovery is
    /// started, waited for, and its failure named. Any other copy is ready.
    /// Never waits on a copy's lock: a copy busy with its recovery is
    /// pending.
    pub(super) fn prepare_replica(&self, assigned: &Assigned) -> Prepared {
        if (assigned.copy.primary && !assigned.relocation_target)
            || assigned.closed
            || !assigned.initializing
            || assigned.recovery != PEER
        {
            return Prepared::Ready;
        }
        let shard = &assigned.shard;
        if let Some(slot) = self.slot(shard) {
            let Ok(held) = slot.try_lock() else {
                return Prepared::Pending;
            };
            if held.allocation_id == assigned.copy.allocation_id {
                match held.job.as_ref().map(|job| job.outcome.clone()) {
                    Some(Recovered::Running) => return Prepared::Pending,
                    Some(Recovered::Done) | None => return Prepared::Ready,
                    Some(Recovered::Dropped) => {
                        drop(held);
                        self.forget_if(shard, &slot);
                        // Started again on the next ask.
                        return Prepared::Pending;
                    }
                    Some(Recovered::Failed(why)) => {
                        drop(held);
                        self.forget_if(shard, &slot);
                        return Prepared::Failed(why);
                    }
                }
            }
            drop(held);
            self.close(shard);
        }
        self.recover(assigned)
    }

    /// Lets go of the replicas the applied state no longer assigns here
    /// whose recovery ended, finished or not, and removes the directory of
    /// those whose index it deleted: the data plane never held them, so it
    /// closes and drops none of them. A copy busy, or with its recovery
    /// running, is left to its recovery.
    pub(super) fn tidy_recoveries(&self) {
        let Some(state) = self.recoveries.committed.get() else {
            return;
        };
        let held: Vec<(Key, Arc<Mutex<Slot>>)> = {
            let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            // ALLOC: one entry a copy held, once a wake with a replica held.
            slots
                .iter()
                .map(|(k, s)| (k.clone(), Arc::clone(s)))
                .collect()
        };
        for ((uuid, id), slot) in held {
            let Ok(mut copy) = slot.try_lock() else {
                continue;
            };
            let ended = matches!(
                copy.job.as_ref().map(|j| &j.outcome),
                Some(Recovered::Done | Recovered::Failed(_) | Recovered::Dropped)
            );
            if !ended || copy.building.is_busy() {
                continue;
            }
            let name = state
                .routing_table
                .indices
                .iter()
                .find(|(_, t)| t.index.uuid == uuid)
                .map(|(name, _)| name.as_str())
                .unwrap_or_default();
            let recovering = Recovering {
                shard: ShardId {
                    index: Index {
                        // ALLOC: the shard id, once an ended recovery a wake.
                        name: name.to_owned(),
                        uuid,
                    },
                    id,
                },
                // ALLOC: as above.
                allocation_id: copy.allocation_id.clone(),
                primary_term: 0,
                primary_relocation: false,
            };
            if self.recoveries.assigned(&state, &recovering) {
                continue;
            }
            drop(copy.shut(false));
            drop(copy);
            self.forget_if(&recovering.shard, &slot);
            if deleted(&state, &recovering.shard.index.uuid) {
                let dir = self.dir(&recovering.shard);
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
        }
    }
}
