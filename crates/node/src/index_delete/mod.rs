//! `DELETE /{index}` and the reclaim drain, over `oss-meta`'s lifecycle with
//! the real shard heads and pins (ADR 0012).
//!
//! Ported from `IndexAdminHandler`'s delete route. An index of few shards no
//! writer held is purged inside the request; a larger one, or a shard a writer held, waits for its
//! reclaim intent, and so does a shard a point in time pinned, which [`DeleteService::drain`] takes once due.

mod heads;
mod params;
mod pins;
mod sizing;
mod timer;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oss_blob::{BlobError, BlobStore};
use oss_coordinator::indices::admin::{
    BACKING_INDEX_PREFIX, DELETE_ACK, check_name, delete_failed, no_such_index, write_index_refusal,
};
use oss_coordinator::route::resolve::Refusal;
use oss_mem::{Pool, Reservation};
use oss_meta::{
    AliasClock, AliasMutations, DescriptorStore, GrowBuf, IndexLifecycle, MetaError, PitClock,
    ReclaimQueue, Target,
};
use oss_rest::{Exception, JSON, Meta, Method, Request, Response, RestError, RouteError, Router};

pub use heads::NodeHeads;
pub use pins::{NoSnapshots, NodePins, SnapshotPins, StoreSnapshotPins};
use sizing::{BREAKER_LABEL, FIRST_BUFFER_BYTES, Sizing, failed};
pub use timer::DrainTimer;

/// The lifetime of an alias reservation a delete's detach takes.
const ALIAS_TTL_MILLIS: i64 = 30_000;

/// Buffers a delete holds: the lifecycle's, its alias mutations' three, the
/// pins' one and the snapshot pins' one.
const BUFFERS: usize = 6;

fn refuse(status: u16, kind: &'static str, reason: impl Into<String>) -> RestError {
    RestError::exception(status, Exception::new(kind, reason))
}

fn refusal(r: Refusal) -> RestError {
    crate::route_util::refused(r)
}

/// Deletes indexes and finishes the deletes whose intents fell due.
pub struct DeleteService {
    pub(crate) writer: std::sync::Weak<crate::writer::WriterRole>,
    descriptors: DescriptorStore,
    queue: ReclaimQueue,
    heads: NodeHeads,
    pins: NodePins,
    clock: PitClock,
    buffer_bytes: usize,
    inline_purge_max_shards: u32,
    leave: Option<crate::index_route::BucketLeave>,
    events: Option<crate::lifecycle_bus::Bus>,
}

/// `index` as the one name a delete takes.
fn single_name(index: &str) -> Result<&str, RestError> {
    check_name(index, false).map_err(refusal)?;
    if index.contains(['*', ',']) || index == "_all" {
        return Err(refuse(
            400,
            "illegal_argument_exception",
            "deleting more than one index in a request is not supported: name one index",
        ));
    }
    Ok(index)
}

impl DeleteService {
    /// A service over `store` under `base`. Each request holds six buffers,
    /// charged to the request-body pool: of 64 KiB first, growing toward
    /// `buffer_bytes`, the largest register, only when a record does not fit.
    ///
    /// # Errors
    ///
    /// [`MetaError`] when the store refuses the base.
    pub fn new(
        (registers, store): (&crate::meta_registers::MetaRegisters, &Arc<dyn BlobStore>),
        base: &str,
        mode: oss_meta::DeleteMode,
        clock: PitClock,
        snapshots: Arc<dyn SnapshotPins>,
        buffer_bytes: usize,
        inline_purge_max_shards: u32,
    ) -> Result<Self, MetaError> {
        let pits = registers.pits(Arc::clone(store), base, Arc::clone(&clock))?;
        Ok(Self {
            // A delete is recorded in the change stripes, so a writer that
            // kept the index stops serving it within a window.
            descriptors: registers
                .descriptors(Arc::clone(store), base, mode)?
                .record_changes_in(registers.stripes(Arc::clone(store), base)?),
            queue: ReclaimQueue::new(Arc::clone(store), base)?,
            heads: NodeHeads::new(
                registers
                    .head_registers(Arc::clone(store), base)
                    .map_err(heads::meta)?,
            ),
            pins: NodePins::new(pits, snapshots, buffer_bytes),
            clock,
            buffer_bytes,
            inline_purge_max_shards,
            writer: std::sync::Weak::new(),
            leave: None,
            events: None,
        })
    }

    /// Publishes `index.deleted` to `bus` after every delete.
    #[must_use]
    pub fn with_events(mut self, bus: crate::lifecycle_bus::Bus) -> Self {
        self.events = Some(bus);
        self
    }

    /// Takes a deleted bucketed index's member out of its bucket through
    /// `leave`: one GET and one PUT of the bucket's manifest, none for an
    /// index that joined no bucket.
    #[must_use]
    pub fn with_bucket_leave(mut self, leave: crate::index_route::BucketLeave) -> Self {
        self.leave = Some(leave);
        self
    }

    /// Best effort: the descriptor is gone, so an entry left behind is never
    /// served, and the delete does not fail for it.
    fn leave_bucket(&self, deleted: &oss_meta::Deleted) {
        if let (Some(leave), Some(bucket)) = (&self.leave, deleted.bucket.as_deref()) {
            let _ = leave(bucket, &deleted.uuid);
        }
    }

    fn now(&self) -> i64 {
        i64::try_from((self.clock)()).unwrap_or(i64::MAX)
    }

    fn lifecycle<'a>(
        &'a self,
        (now, pause): (&'a dyn Fn() -> i64, &'a dyn Fn(Duration)),
        pins: &'a dyn oss_meta::ShardPins,
        sizing: Option<(&Sizing<'a>, GrowBuf<'a>)>,
    ) -> IndexLifecycle<'a> {
        let fixed = if sizing.is_some() {
            0
        } else {
            self.buffer_bytes
        };
        let mut aliases = AliasMutations::new(
            &self.descriptors,
            AliasClock {
                now_millis: now,
                pause,
            },
            ALIAS_TTL_MILLIS,
            fixed,
        );
        if let Some((sizing, _)) = &sizing {
            aliases = aliases.with_buffers(|| sizing.buffer());
        }
        let mut lifecycle = IndexLifecycle::new(
            &self.descriptors,
            aliases,
            &self.queue,
            &self.heads,
            pins,
            fixed,
        );
        if let Some((_, buf)) = sizing {
            lifecycle = lifecycle.with_buffer(buf);
        }
        lifecycle
            .with_inline_purge_limit(self.inline_purge_max_shards)
            .with_repurge_pinned(true)
    }

    fn delete_root(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let missing = params::check(req)?;
        let index = req
            .param("index")
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                refuse(
                    400,
                    "action_request_validation_exception",
                    "Validation Failed: 1: index / indices is missing;",
                )
            })?;
        self.delete_selected(&index, missing, req, resp)
    }

    /// `DELETE /{index}`.
    pub fn delete(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let missing = params::check(req)?;
        let index = req
            .path_param("index")
            .ok_or_else(|| RestError::illegal_argument("an index is required"))?;
        self.delete_selected(&index, missing, req, resp)
    }

    fn delete_selected(
        &self,
        index: &str,
        missing: params::MissingIndex,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let single = single_name(index)?;
        req.body().reserve(
            FIRST_BUFFER_BYTES
                .min(self.buffer_bytes)
                .saturating_mul(BUFFERS),
        )?;
        // A growth is reserved from the same pool and held to the request's end.
        let budget = req.body().budget();
        let grown: Mutex<Option<Reservation>> = Mutex::new(None);
        let refused = Mutex::new(None);
        let grow = |bytes: usize| {
            let mut grown = grown.lock().unwrap_or_else(PoisonError::into_inner);
            let reserved = match grown.as_mut() {
                Some(held) => held.try_grow(bytes),
                None => budget
                    .try_reserve(Pool::RequestBodies, bytes)
                    .map(|held| *grown = Some(held)),
            };
            reserved.map_err(|e| {
                *refused.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(RestError::circuit_breaking(&e, BREAKER_LABEL));
                MetaError::Blob(BlobError::Busy)
            })
        };
        let sizing = Sizing {
            max: self.buffer_bytes,
            grow: &grow,
            refused: &refused,
        };
        let deleted = self.delete_named(single, req.principal().unwrap_or_default(), &sizing);
        match deleted {
            Ok(()) => {}
            Err(e) if e.status() == 404 => match missing {
                params::MissingIndex::Ignored => {}
                params::MissingIndex::Concrete => return Err(e),
                params::MissingIndex::RequiredExpression => {
                    // ALLOC: bounded index name and fixed metadata for the empty resolution.
                    let exception = Exception::new(
                        "index_not_found_exception",
                        format!("no such index [{single}]"),
                    )
                    .with_meta("index", Meta::Str(single.to_owned()))
                    .with_meta("resource.id", Meta::Str(single.to_owned()))
                    .with_meta("resource.type", Meta::Str("index_expression".to_owned()))
                    .with_meta("index_uuid", Meta::Str("_na_".to_owned()));
                    return Err(RestError::exception(404, exception));
                }
            },
            Err(e) => return Err(e),
        }
        resp.send(200, JSON, DELETE_ACK.as_bytes())
    }

    /// Deletes `index` as the route does, for the index state management
    /// runner: the same checks, the same delete, the same event. The runner
    /// takes one step at a time, so the route's buffers are not reserved.
    ///
    /// # Errors
    ///
    /// The reason the index could not be deleted.
    pub fn delete_index(&self, index: &str) -> Result<(), String> {
        let reason = |e: RestError| {
            e.as_exception()
                .map_or_else(|| "the delete failed".to_owned(), |x| x.reason().to_owned())
        };
        let name = single_name(index).map_err(reason)?;
        let unreserved = |_: usize| Ok(());
        let refused = Mutex::new(None);
        let sizing = Sizing {
            max: self.buffer_bytes,
            grow: &unreserved,
            refused: &refused,
        };
        self.delete_named(name, "", &sizing).map_err(reason)
    }

    /// The delete of one checked name, for `principal`, through buffers
    /// that start at 64 KiB and grow as `sizing` says.
    fn delete_named(
        &self,
        index: &str,
        principal: &str,
        sizing: &Sizing<'_>,
    ) -> Result<(), RestError> {
        // One buffer for every descriptor read, so one grown for a long
        // descriptor is not grown again.
        let mut buf = sizing.buffer();
        let read = buf
            .run(|buf| {
                Ok(self
                    .descriptors
                    .get(index, buf)?
                    .map(|record| crate::metadata_block::check_settings(index, record.settings)))
            })
            .map_err(failed("metadata_block_failure", sizing.refused))?;
        if let Some(blocked) = read {
            blocked?;
        }
        if index.starts_with(BACKING_INDEX_PREFIX)
            && let Some(stream) = self.stream_writing_to(index, sizing, &mut buf)?
        {
            return Err(refusal(write_index_refusal(index, &stream)));
        }
        let now = || self.now();
        let pause = |d: Duration| std::thread::sleep(d);
        let pins = self.pins.through(sizing.buffer());
        let deleted = self
            .lifecycle((&now, &pause), &pins, Some((sizing, buf)))
            .delete_index_with(index, None, self.now(), |uuid, shards| {
                self.deleted(index, uuid, shards)
            })
            .map_err(failed("index_delete_failure", sizing.refused))?;
        match deleted {
            Some(done) => {
                self.leave_bucket(&done);
                if let Some(bus) = &self.events {
                    bus.publish(
                        "index.deleted",
                        principal,
                        index,
                        u64::try_from(self.now()).unwrap_or(0),
                    );
                }
                Ok(())
            }
            // The pass found no index, or a change to it won the race.
            None => Err(refusal(if self.exists(index, sizing) {
                delete_failed(index, true)
            } else {
                no_such_index(index)
            })),
        }
    }

    /// The data stream whose write index `index` is, found through the
    /// aliases its descriptor hints: one read, and one more for each hint.
    fn stream_writing_to(
        &self,
        index: &str,
        sizing: &Sizing<'_>,
        buf: &mut GrowBuf<'_>,
    ) -> Result<Option<String>, RestError> {
        let failed = failed("index_delete_failure", sizing.refused);
        let hints: Option<Vec<String>> = buf
            .run(|buf| {
                Ok(self.descriptors.get(index, buf)?.map(|record| {
                    // ALLOC: one name a hint, bounded by the descriptor.
                    record.aliased_by.iter().map(|n| n.to_string()).collect()
                }))
            })
            .map_err(failed)?;
        for name in hints.unwrap_or_default() {
            let writes = buf
                .run(|buf| {
                    Ok(match self.descriptors.resolve(&name, buf)?.target {
                        Target::Alias(alias) => {
                            alias.data_stream && alias.write_index() == Some(index)
                        }
                        _ => false,
                    })
                })
                .map_err(failed)?;
            if writes {
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    /// What [`DeleteService::remove`] holds while it runs, for a caller to
    /// reserve before it may need one.
    #[must_use]
    pub fn remove_bytes(&self) -> usize {
        self.buffer_bytes.saturating_mul(BUFFERS)
    }

    /// Deletes `index` only while it is still the incarnation `uuid`: what a
    /// restore that failed undoes of what it created, without touching an
    /// index another request created under the name since. The caller
    /// reserves [`DeleteService::remove_bytes`].
    ///
    /// # Errors
    ///
    /// [`MetaError`] from any step of the delete.
    pub fn remove(&self, index: &str, uuid: &str) -> Result<bool, MetaError> {
        let now = || self.now();
        let pause = |d: Duration| std::thread::sleep(d);
        let deleted = self
            .lifecycle((&now, &pause), &self.pins, None)
            .delete_index_with(index, Some(uuid), self.now(), |id, shards| {
                self.deleted(index, id, shards)
            })?;
        if let Some(done) = &deleted {
            self.leave_bucket(done);
        }
        Ok(deleted.is_some())
    }

    /// Retires `index`, sealed for a move that ended at another cluster:
    /// the one delete its seal lets pass, asked no change check and no
    /// metadata block. `None` when there is no such index or a change to it
    /// won, else how many aliases still name it. The caller decides the
    /// move ended and reserves [`DeleteService::remove_bytes`]. Published as
    /// `index.deleted` by `principal`.
    ///
    /// # Errors
    ///
    /// 409 when the index is not sealed; [`MetaError`] from any step.
    pub fn retire(&self, index: &str, principal: &str) -> Result<Option<usize>, MetaError> {
        let now = || self.now();
        let pause = |d: Duration| std::thread::sleep(d);
        let retired = self
            .lifecycle((&now, &pause), &self.pins, None)
            .retire_index_with(index, None, self.now(), |id, shards| {
                self.deleted(index, id, shards);
            })?;
        let Some(done) = retired else {
            return Ok(None);
        };
        self.leave_bucket(&done);
        if let Some(bus) = &self.events {
            bus.publish(
                "index.deleted",
                principal,
                index,
                u64::try_from(self.now()).unwrap_or(0),
            );
        }
        Ok(Some(done.aliases_left))
    }

    fn deleted(&self, index: &str, uuid: &str, shards: u32) {
        if let Some(writer) = self.writer.upgrade() {
            writer.deleted_index(index, uuid, shards);
        }
    }

    /// Whether `index` has a descriptor.
    fn exists(&self, index: &str, sizing: &Sizing<'_>) -> bool {
        // Only on a delete that found nothing to delete.
        sizing
            .buffer()
            .run(|buf| Ok(self.descriptors.get(index, buf)?.is_some()))
            .unwrap_or(false)
    }

    /// Takes the reclaim intents that are due and finishes their deletes,
    /// answering how many it took. One LIST when nothing is due.
    ///
    /// # Errors
    ///
    /// [`MetaError`] when the queue cannot be listed.
    pub fn drain(&self) -> Result<usize, MetaError> {
        let now = || self.now();
        let pause = |d: Duration| std::thread::sleep(d);
        let mut lifecycle = self.lifecycle((&now, &pause), &self.pins, None);
        let at = self.now();
        self.queue.drain(at, &|_| true, &mut |intent| {
            lifecycle.reclaim_at(intent, at)
        })
    }
}

/// The delete route added to `router`.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<DeleteService>) -> Result<Router, RouteError> {
    let root = Arc::clone(&service);
    router
        .route(
            Method::Delete,
            "/",
            params::NAMES,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| root.delete_root(req, resp),
        )?
        .route(
            Method::Delete,
            "/{index}",
            params::NAMES,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.delete(req, resp),
        )
}
