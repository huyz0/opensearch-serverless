//! A bulk on a stock primary: sources read before the copy is locked
//! ([`super::read_ahead`]), operations applied and a translog sync taken
//! holding it, then a segment the writer is due to flush built and the
//! translog fsynced after letting it go, so the next bulk applies meanwhile
//! ([spec](../../../../../docs/specs/stock-write-path/SPEC.md)).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(test)]
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use lucene_store::FsDirectory;
use oss_stock_engine::engine::{
    EngineError, Fast, LocalShard, PendingSync, TakenFlush, build_flush,
};
use oss_stock_engine::seqno::UNASSIGNED_SEQ_NO;
use oss_stock_wire::shard::ShardId;
use oss_transport::actions::write::{
    BulkOperation, BulkOutcome, BulkRequest, BulkResponse, Versioned,
};
use oss_transport::exception::RemoteException;
use oss_writer::index::{Expect, Outcome, Refused, VersionType};

use super::read_ahead;
use super::shards::{StockShards, lock, lock_now};
use super::slot::Slot;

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
fn apply(
    engine: &mut LocalShard<'_>,
    op: &BulkOperation<'_>,
    ahead: Option<Fast>,
) -> Result<BulkOutcome, EngineError> {
    let expect = expect(op);
    let routing = op.routing.as_deref();
    let written = if op.deletion {
        engine.delete(&op.id, routing, &expect)
    } else {
        engine.index_read(
            &op.id,
            op.source.as_bytes(),
            routing,
            op.require_absent,
            &expect,
            ahead,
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

/// Whether a bulk builds a segment it took from the copy's writer: until
/// it publishes it, nothing but bulks may use the copy, as nothing may
/// commit with a flush in flight.
#[derive(Default)]
pub(crate) struct Building {
    state: Mutex<State>,
    idle: Condvar,
    /// Segments built so far.
    pub(super) builds: AtomicU64,
    /// Holds the next build between its take and its build, for a test.
    #[cfg(test)]
    pub(super) pause: Mutex<Option<(SyncSender<()>, Receiver<()>)>>,
    /// Holds the next sync between its take and its run, for a test.
    #[cfg(test)]
    pub(super) sync_pause: Mutex<Option<(SyncSender<()>, Receiver<()>)>>,
}

#[derive(Default)]
struct State {
    busy: bool,
    /// Holders waiting for the build that may commit: bulks take no flush
    /// while there are any, so a build cannot follow a build past them.
    waiters: usize,
}

impl Building {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a segment is being built.
    pub(super) fn is_busy(&self) -> bool {
        self.state().busy
    }

    /// Whether a holder that may commit waits for a build.
    fn waited_on(&self) -> bool {
        self.state().waiters != 0
    }

    /// Marks a build begun or ended; the end wakes every waiter. Called
    /// holding the copy's lock, so a holder that saw no build sees none
    /// until it lets the lock go.
    pub(super) fn set(&self, on: bool) {
        self.state().busy = on;
        if on {
            self.builds.fetch_add(1, Ordering::Relaxed);
        } else {
            self.idle.notify_all();
        }
    }

    /// Waits until no segment is being built, counted as a waiter when
    /// `counted`; called without the copy's lock, which the build takes
    /// again to publish.
    pub(super) fn wait(&self, counted: bool) {
        let mut state = self.state();
        if counted {
            state.waiters = state.waiters.saturating_add(1);
        }
        while state.busy {
            state = self
                .idle
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if counted {
            state.waiters = state.waiters.saturating_sub(1);
        }
    }
}

/// Locks `slot` for a bulk: at once, unless a segment is being built and
/// the documents buffered since have outgrown it, when the bulk waits for
/// the build (`DocumentsWriterFlushControl`'s stall).
pub(super) fn lock_bulk(slot: &Mutex<Slot>) -> MutexGuard<'_, Slot> {
    loop {
        let mut held = lock_now(slot);
        let stalled = held.building.is_busy() && held.with(|s| s.flush_stalled()) == Some(true);
        if !stalled {
            return held;
        }
        let building = Arc::clone(&held.building);
        drop(held);
        building.wait(false);
    }
}

/// Ends a build when dropped, so a build that unwinds still lets the
/// copy's other users in.
struct Built(Arc<Building>);

impl Drop for Built {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl StockShards {
    /// Applies `request` to the primary copy it names.
    pub(super) fn bulk_copy(
        &self,
        request: BulkRequest<'_>,
    ) -> Result<BulkResponse, RemoteException> {
        let uuid = request.index_uuid.as_deref();
        let (shard, slot) = self.requested(&request.index, uuid, request.shard)?;
        let plan = if read_ahead::wanted(&request.operations) {
            self.run_held(&shard, &slot, lock_now(&slot), |engine, _| {
                Ok(engine.fast_plan())
            })?
        } else {
            None
        };
        let mut ahead = read_ahead::read(plan.as_ref(), &request.operations);
        // A refresh commits, which waits for a segment in flight.
        let held = if request.refresh {
            lock(&slot)
        } else {
            lock_bulk(&slot)
        };
        let building = Arc::clone(&held.building);
        let dir = held.directory();
        // A refresh commits, so takes no flush; nor does a bulk while a
        // holder that may commit waits, so builds cannot follow each other
        // past it. Those flush in place, as before.
        let defer = !request.refresh && !building.waited_on() && dir.is_some();
        let (outcomes, taken, pending) = self.run_held(&shard, &slot, held, |engine, group| {
            engine.begin_group();
            engine.defer_flush(defer);
            let applied = (|| {
                // ALLOC: one outcome an operation of the request.
                let outcomes = request
                    .operations
                    .iter()
                    .zip(ahead.iter_mut())
                    .map(|(op, read)| apply(engine, op, read.take()))
                    .collect::<Result<Vec<BulkOutcome>, EngineError>>()?;
                let taken = if defer { engine.take_flush()? } else { None };
                Ok::<_, EngineError>((outcomes, taken))
            })();
            engine.defer_flush(false);
            let (outcomes, taken) = applied?;
            if taken.is_some() {
                // Set holding the copy, so no holder after this sees it free.
                building.set(true);
            }
            let built = taken.map(|t| (Built(Arc::clone(&building)), t));
            // Bounded by every in-sync copy, this one at what it processed.
            let processed = engine.processed_checkpoint();
            engine.set_global_checkpoint(group.map_or(processed, |g| g.advance(processed)));
            // A refresh commits, which syncs holding the copy anyway.
            let pending = if request.refresh {
                engine.sync()?;
                engine.refresh()?;
                None
            } else {
                Some(engine.take_sync()?)
            };
            Ok((outcomes, built, pending))
        })?;
        // Built first: holders waiting for the build need not wait for the
        // fsync too. The answer waits for both.
        if let Some(((built, taken), dir)) = taken.zip(dir) {
            self.build(&shard, &slot, (taken, &dir), built)?;
        }
        if let Some(pending) = pending {
            self.sync(&shard, &slot, pending, &building)?;
        }
        Ok(BulkResponse {
            // ALLOC: the node id, once a request.
            owner_node_id: self.node_id.clone(),
            outcomes,
            refreshed: request.refresh,
        })
    }

    /// Makes `pending` durable without holding the copy, so other bulks
    /// apply meanwhile and syncs waiting behind one fsync share the next
    /// (`TranslogWriter.syncUpTo`); then records it holding the copy again.
    fn sync(
        &self,
        shard: &ShardId,
        slot: &Arc<Mutex<Slot>>,
        pending: PendingSync,
        _building: &Building,
    ) -> Result<(), RemoteException> {
        #[cfg(test)]
        {
            let pause = _building.sync_pause.lock().unwrap().take();
            if let Some((started, go)) = pause {
                started.send(()).unwrap();
                go.recv().unwrap();
            }
        }
        let ran = pending.run();
        self.run_held(shard, slot, lock_now(slot), |engine, _| {
            engine.finish_sync(ran)
        })
    }

    /// Builds the segment `taken` from the copy without holding it, then
    /// publishes it holding it again; a failed build fails the copy.
    fn build(
        &self,
        shard: &ShardId,
        slot: &Arc<Mutex<Slot>>,
        (taken, dir): (TakenFlush, &FsDirectory),
        built: Built,
    ) -> Result<(), RemoteException> {
        #[cfg(test)]
        {
            let pause = built.0.pause.lock().unwrap().take();
            if let Some((started, go)) = pause {
                started.send(()).unwrap();
                go.recv().unwrap();
            }
        }
        let segment = catch_unwind(AssertUnwindSafe(|| build_flush(taken, dir)));
        let mut held = lock_now(slot);
        let published = held.with(|engine| match segment {
            Ok(segment) => engine.publish_flush(segment),
            // The taken documents can be neither published nor abandoned:
            // the copy fails, and its translog replays them on a reopen.
            Err(_) => Err(engine.fail_build("building a segment panicked")),
        });
        drop(built);
        match published {
            Some(Err(e)) => Err(self.failed(shard, (slot, held), &e)),
            // Only a failed engine shuts a copy, and it waits for this build
            // first: published, the segment is the engine's.
            Some(Ok(())) | None => Ok(()),
        }
    }
}
