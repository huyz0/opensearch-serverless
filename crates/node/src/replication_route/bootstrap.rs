//! A follow's first copy: each leader shard's published commit copied into
//! the follower on a thread of the node that started it, then the record
//! moved to `syncing`, or to `failed` naming why.
//!
//! Each step asks the record, one GET, just before it lands, so no step
//! lands after a `_stop` (see `oss_meta::FollowCopy::follow_shard`).

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_meta::{CopyBuffers, FollowCopy, RestoreError};
use oss_rest::RestError;

use super::{ReplicationService, refuse};
use crate::doc_route::scratch::{Detached, Scratch};
use crate::writer::migrate::follow::{self, Follow, State};

/// The bytes of each copy buffer.
const COPY_BYTES: usize = 1 << 20;
/// The most a follower or leader commit register holds, as the writer reads it.
const MANIFEST_BYTES: usize = 4 << 20;
/// The tries at a shard whose follower manifest another step moved first.
const TRIES: u32 = 3;

/// A started follow and where its leader is read.
pub(super) struct Job {
    pub(super) record: Follow,
    /// The record's generation as `_start` wrote it.
    pub(super) generation: u64,
    pub(super) leader: Arc<dyn BlobStore>,
    pub(super) leader_base: String,
}

impl ReplicationService {
    pub(super) fn spawn_bootstrap(self: &Arc<Self>, job: Job) -> Result<(), RestError> {
        let me = Arc::clone(self);
        std::thread::Builder::new()
            .name("replication-bootstrap".to_owned())
            .spawn(move || me.bootstrap(&job))
            .map(drop)
            .map_err(|_| {
                refuse(
                    503,
                    "node_unavailable",
                    "this node cannot start a thread for the replication",
                )
            })
    }

    /// Whether `record`'s follow is still the one running: active, into
    /// the same follower, started at the same time. One GET; an unread
    /// record is no.
    fn still_following(&self, record: &Follow) -> bool {
        matches!(
            follow::read(&*self.store, &self.base, &record.follower),
            Ok(Some((held, _))) if held.state.is_active()
                && held.follower_uuid == record.follower_uuid
                && held.started_millis == record.started_millis
        )
    }

    fn bootstrap(&self, job: &Job) {
        let outcome = self.copy_all(job);
        let (state, reason) = match outcome {
            Ok(()) => (State::Syncing, None),
            // Stopped, or another follow replaced this one: nothing to write.
            Err(RestoreError::Cancelled) => return,
            // ALLOC: one reason a failed follow.
            Err(e) => (State::Failed, Some(e.to_string())),
        };
        if let Err(e) = self.move_record(job, state, reason) {
            oss_obs::warn!(
                "replication record not moved after its first copy",
                index = job.record.follower.as_str(),
                reason = e.as_str()
            );
        }
    }

    fn copy_all(&self, job: &Job) -> Result<(), RestoreError> {
        let record = &job.record;
        let mut scratch = Detached::new(self.budget.clone());
        let held = COPY_BYTES.saturating_mul(2).saturating_add(MANIFEST_BYTES);
        scratch
            .reserve(held)
            .map_err(|_| RestoreError::Unsupported("no memory for the copy's buffers"))?;
        // ALLOC: two copy buffers and one register buffer a follow, reserved above.
        let (mut read, mut write) = (vec![0u8; COPY_BYTES], vec![0u8; COPY_BYTES]);
        let mut manifest = vec![0u8; MANIFEST_BYTES];
        let copy = FollowCopy::new(
            Arc::clone(&job.leader),
            &job.leader_base,
            Arc::clone(&self.store),
            &self.base,
        )
        .with_state(Arc::clone(&self.shards));
        let may_land = || self.still_following(record);
        for shard in 0..record.shards {
            let mut tries = 0;
            loop {
                let step = copy.follow_shard(
                    (&record.leader_index, &record.leader_uuid, shard),
                    (&record.follower, &record.follower_uuid, shard),
                    &mut manifest,
                    &mut CopyBuffers {
                        read: &mut read,
                        write: &mut write,
                    },
                    &|| false,
                    &may_land,
                );
                match step {
                    Ok(_) => break,
                    Err(RestoreError::Conflict { .. }) if tries < TRIES => {
                        tries = tries.saturating_add(1)
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }

    /// Moves `job`'s record to `state` while it is still this follow and
    /// active: one swap, and a GET and a swap more a conflict.
    fn move_record(&self, job: &Job, state: State, reason: Option<String>) -> Result<(), String> {
        let mut next = job.record.clone();
        next.state = state;
        next.reason = reason;
        let mut generation = job.generation;
        for _ in 0..TRIES {
            if follow::swap(&*self.store, &self.base, generation, &next)?.is_some() {
                return Ok(());
            }
            let Some((held, at)) = follow::read(&*self.store, &self.base, &next.follower)? else {
                return Ok(());
            };
            if !held.state.is_active()
                || held.follower_uuid != next.follower_uuid
                || held.started_millis != next.started_millis
            {
                return Ok(());
            }
            generation = at;
        }
        Err("the record kept changing".to_owned())
    }
}
