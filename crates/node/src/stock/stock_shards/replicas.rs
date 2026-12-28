//! The replica side of [`StockShards`]: a replica that recovers from its
//! peer is started, waited for and opened here, and a recovery given up is
//! let go.

use std::sync::{Arc, Mutex, PoisonError};

use oss_stock_wire::shard::{Index, ShardId};

use super::super::data_plane::{Assigned, Engine, Prepared};
use super::recovery::{Job, Outcome as Recovered, Recovering};
use super::shards::{NOT_RECOVERED, PEER, StockShards, key, lock};
use super::slot::Slot;

impl StockShards {
    /// Forgets `shard`'s copy if it is still `slot`.
    pub(super) fn forget_if(&self, shard: &ShardId, slot: &Arc<Mutex<Slot>>) {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if slots
            .get(&key(shard))
            .is_some_and(|held| Arc::ptr_eq(held, slot))
        {
            slots.remove(&key(shard));
        }
    }

    /// Starts the recovery of the replica `assigned`.
    pub(super) fn recover(&self, assigned: &Assigned) -> Prepared {
        let shard = &assigned.shard;
        let slot = Arc::new(Mutex::new(Slot::recovering(
            &self.dir(shard),
            &assigned.copy.allocation_id,
        )));
        lock(&slot).job = Some(Job {
            recovery_id: 0,
            seen: std::collections::HashSet::new(),
            outcome: Recovered::Running,
        });
        {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            // ALLOC: one entry a replica recovered.
            slots.insert(key(shard), Arc::clone(&slot));
        }
        let copy = Recovering {
            shard: shard.clone(),
            allocation_id: assigned.copy.allocation_id.clone(),
            primary_term: assigned.copy.primary_term,
        };
        match self.recoveries.spawn(copy, Arc::clone(&slot)) {
            Ok(()) => Prepared::Pending,
            Err(e) => {
                self.forget_if(shard, &slot);
                Prepared::Failed(format!("the recovery did not start: {e}"))
            }
        }
    }

    /// Opens the replica `assigned` its recovery filled.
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
    pub(super) fn prepare_replica(&self, assigned: &Assigned) -> Prepared {
        if assigned.copy.primary
            || assigned.closed
            || !assigned.initializing
            || assigned.recovery != PEER
        {
            return Prepared::Ready;
        }
        let shard = &assigned.shard;
        if let Some(slot) = self.slot(shard) {
            let held = lock(&slot);
            if held.allocation_id == assigned.copy.allocation_id {
                match held.job.as_ref().map(|job| job.outcome.clone()) {
                    Some(Recovered::Running) => return Prepared::Pending,
                    Some(Recovered::Done) | None => return Prepared::Ready,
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

    /// Lets go of the replicas whose recovery failed and that the applied
    /// state no longer assigns here.
    pub(super) fn tidy_recoveries(&self) {
        let Some(state) = self.recoveries.committed.get() else {
            return;
        };
        let given_up: Vec<(ShardId, Arc<Mutex<Slot>>)> = {
            let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            slots
                .iter()
                .filter_map(|((uuid, id), slot)| {
                    let held = lock(slot);
                    let failed = matches!(
                        held.job.as_ref().map(|j| &j.outcome),
                        Some(Recovered::Failed(_))
                    );
                    let index = state
                        .routing_table
                        .indices
                        .iter()
                        .find(|(_, t)| &t.index.uuid == uuid)
                        .map_or_else(String::new, |(name, _)| name.clone());
                    let copy = Recovering {
                        shard: ShardId {
                            index: Index {
                                name: index,
                                uuid: uuid.clone(),
                            },
                            id: *id,
                        },
                        allocation_id: held.allocation_id.clone(),
                        primary_term: 0,
                    };
                    (failed && !self.recoveries.assigned(&state, &copy))
                        .then(|| (copy.shard, Arc::clone(slot)))
                })
                .collect()
        };
        for (shard, slot) in given_up {
            self.forget_if(&shard, &slot);
        }
    }
}
