//! A follow's first copy: each leader shard's published commit copied into
//! the follower on a thread of the node that started it, then the record
//! moved to `syncing`, or to `failed` naming why.
//!
//! Each step asks the record, one GET, just before it lands, so no step
//! lands after a `_stop` (see `oss_meta::FollowCopy::follow_shard`).

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::BlobStore;
use oss_meta::{CopyBuffers, FollowCopy, Followed, RestoreError};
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
/// How often a copy in progress reads its record, to stop with a stop.
const RECHECK_MILLIS: u64 = 5_000;
/// How often a copy held back by its node's lease looks at it again.
const LEASE_WAIT_MILLIS: u64 = 5_000;
/// How long such a copy waits for its lease before it ends, left to a
/// takeover: four lease lifetimes of the default.
const LEASE_GIVE_UP_MILLIS: u64 = 240_000;
/// The waits before each try at writing a first copy's end.
const MOVE_WAITS_MILLIS: [u64; 5] = [0, 1_000, 5_000, 30_000, 120_000];

/// A started follow and where its leader is read.
pub(super) struct Job {
    pub(super) record: Follow,
    /// The record's generation as `_start` wrote it.
    pub(super) generation: u64,
    pub(super) leader: Arc<dyn BlobStore>,
    pub(super) leader_base: String,
}

impl ReplicationService {
    /// Starts `job`'s copy on a thread of its own; when no thread can be
    /// started, the record is moved to `failed` naming why.
    pub(super) fn spawn_bootstrap(self: &Arc<Self>, job: Job) -> Result<(), RestError> {
        let me = Arc::clone(self);
        let shared = Arc::new(job);
        let handed = Arc::clone(&shared);
        self.first_running(&shared.record.follower, true);
        let spawned = std::thread::Builder::new()
            .name("replication-bootstrap".to_owned())
            .spawn(move || {
                // Noted as running until the copy returns, or panics.
                let _running = Running(&me, &handed.record.follower);
                me.bootstrap(&handed);
            });
        if spawned.is_ok() {
            return Ok(());
        }
        self.first_running(&shared.record.follower, false);
        let why = "this node cannot start a thread for the replication";
        // ALLOC: error path; one reason.
        let _ = self.move_record(&shared, State::Failed, Some(why.to_owned()));
        Err(refuse(503, "node_unavailable", why))
    }

    /// Notes the first copy into `follower` as running in this process, or
    /// no longer.
    fn first_running(&self, follower: &str, running: bool) {
        let mut set = self
            .first_copies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if running {
            // ALLOC: one name a first copy running here, at most one a
            // follow this node started or took over.
            set.insert(follower.to_owned());
        } else {
            set.remove(follower);
        }
    }

    /// Whether the first copy into `follower` runs in this process now.
    pub(super) fn first_copy_runs(&self, follower: &str) -> bool {
        self.first_copies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(follower)
    }

    /// How many first copies run in this process now.
    pub(super) fn first_copies_running(&self) -> usize {
        self.first_copies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Whether `record`'s follow is still the one running: active, into
    /// the same follower, started at the same time, and in its first copy
    /// by the same process. One GET, tried again
    /// after a short wait when the store fails; a record that stays
    /// unread is an error, never taken as an end.
    pub(super) fn still_following(&self, record: &Follow) -> Result<bool, String> {
        let mut last = String::new();
        for wait in [0u64, 100, 500, 2_000] {
            std::thread::sleep(Duration::from_millis(wait));
            match follow::read(&*self.store, &self.base, &record.follower) {
                Ok(held) => {
                    return Ok(matches!(
                        held,
                        Some((held, _)) if held.state.is_active() && same_run(&held, record)
                    ));
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn bootstrap(&self, job: &Job) {
        let mut outcome = self.copy_all(job);
        // A copy held back while this node's lease did not stand goes on
        // once it stands again, while the record is still this copy's.
        let waited = Instant::now();
        while matches!(outcome, Err(None))
            && !self.role.lease_standing()
            && waited.elapsed() < Duration::from_millis(LEASE_GIVE_UP_MILLIS)
        {
            std::thread::sleep(Duration::from_millis(LEASE_WAIT_MILLIS));
            if !self.role.lease_standing() {
                continue;
            }
            if !matches!(self.still_following(&job.record), Ok(true)) {
                break;
            }
            outcome = self.copy_all(job);
        }
        let (state, reason) = match outcome {
            Ok(()) => (State::Syncing, None),
            // Stopped, or another follow replaced this one: nothing to write.
            Err(None) => {
                self.role.follow_ended(&job.record.follower_uuid);
                return;
            }
            Err(Some(why)) => (State::Failed, Some(why)),
        };
        match self.move_record_retried(job, state, reason) {
            // The bucket's server takes a syncing follow on from here; a
            // failed one's entry is marked final, so no server reads it.
            Ok(true) if state == State::Syncing => self.nudge_server(&job.record.follower),
            Ok(true) => self.mark_final(&job.record),
            // Stopped or replaced as its last step landed.
            Ok(false) => self.role.follow_ended(&job.record.follower_uuid),
            Err(e) => {
                oss_obs::warn!(
                    "replication record not moved after its first copy",
                    index = job.record.follower.as_str(),
                    reason = e.as_str()
                );
            }
        }
    }

    /// Copies each shard once. `Err(None)` for a follow that ended
    /// meanwhile, `Err(Some(why))` for one that failed.
    fn copy_all(&self, job: &Job) -> Result<(), Option<String>> {
        let record = &job.record;
        let mut scratch = Detached::new(self.budget.clone());
        let held = COPY_BYTES.saturating_mul(2).saturating_add(MANIFEST_BYTES);
        scratch
            .reserve(held)
            // ALLOC: error path; one message.
            .map_err(|_| Some("no memory for the copy's buffers".to_owned()))?;
        // ALLOC: two copy buffers and one register buffer a follow, reserved above.
        let (mut read, mut write) = (vec![0u8; COPY_BYTES], vec![0u8; COPY_BYTES]);
        let mut manifest = vec![0u8; MANIFEST_BYTES];
        let copy = FollowCopy::new(
            Arc::clone(&job.leader),
            &job.leader_base,
            Arc::clone(&self.store),
            &self.base,
        )
        .with_state(Arc::clone(&self.shards))
        .with_leader_bucket(record.leader_bucket.as_deref());
        // A record that stays unread fails the follow rather than ending it
        // unseen; a step it refused is then not a stop.
        let unread: Cell<Option<String>> = Cell::new(None);
        // Nothing lands while this node's lease does not stand: a node
        // the members no longer count may have had its copy taken over.
        let ask = || match self
            .role
            .lease_standing()
            .then(|| self.still_following(record))
        {
            None => false,
            Some(Ok(following)) => following,
            Some(Err(e)) => {
                unread.set(Some(e));
                false
            }
        };
        // A stop is also seen while files copy, at most one GET a
        // `RECHECK_MILLIS`, so a stopped follow stops copying.
        let checked = Cell::new(Instant::now());
        let cancel = || {
            if checked.get().elapsed() < Duration::from_millis(RECHECK_MILLIS) {
                return false;
            }
            checked.set(Instant::now());
            !ask()
        };
        // Why the step failed, or `None` for a follow that ended.
        let ended = |e: RestoreError| match (unread.take(), e) {
            // ALLOC: error path; one message.
            (Some(why), _) => Some(format!("the follow's record could not be read: {why}")),
            (None, RestoreError::Cancelled) => None,
            // ALLOC: error path; one message.
            (None, e) => Some(e.to_string()),
        };
        for shard in 0..record.shards {
            // One GET a shard after the first, so a stop ends the copy
            // between shards.
            if shard > 0 && !ask() {
                return Err(ended(RestoreError::Cancelled));
            }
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
                    &cancel,
                    &ask,
                );
                match step {
                    Ok(Followed::Landed { term, manifest, .. }) => {
                        // The files the landed manifest drops are the
                        // janitor's to judge.
                        self.role.follow_landed(
                            &record.follower,
                            &record.follower_uuid,
                            shard,
                            term,
                        );
                        self.role.follow_published(
                            &record.follower,
                            &record.follower_uuid,
                            shard,
                            &manifest,
                        );
                        break;
                    }
                    Ok(_) => break,
                    Err(RestoreError::Conflict { .. }) if tries < TRIES => {
                        tries = tries.saturating_add(1);
                    }
                    Err(e) => return Err(ended(e)),
                }
            }
        }
        Ok(())
    }

    /// [`Self::move_record`], tried again with a backoff while the store
    /// fails: a first copy whose end is never written stays `bootstrapping`
    /// under a live process, which no server takes over.
    fn move_record_retried(
        &self,
        job: &Job,
        state: State,
        reason: Option<String>,
    ) -> Result<bool, String> {
        let mut last = String::new();
        for wait in MOVE_WAITS_MILLIS {
            std::thread::sleep(Duration::from_millis(wait));
            match self.move_record(job, state, reason.clone()) {
                Ok(moved) => return Ok(moved),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Moves `job`'s record to `state` while it is still this follow and
    /// active: `false` when it no longer is.
    fn move_record(&self, job: &Job, state: State, reason: Option<String>) -> Result<bool, String> {
        Ok(self
            .rewrite(&job.record, job.generation, state, reason)?
            .is_some())
    }

    /// Writes `record`, last read or written at `generation`, with `state`
    /// and `reason` while it is still this follow, in the state it was read
    /// in and run by the same process (a first copy another node took over
    /// is no longer this one's to move): one swap, and
    /// a GET and a swap more a conflict. The generation written, or `None`
    /// when the follow is no longer this one or active.
    pub(super) fn rewrite(
        &self,
        record: &Follow,
        mut generation: u64,
        state: State,
        reason: Option<String>,
    ) -> Result<Option<u64>, String> {
        // ALLOC: one record a write, as its record is.
        let mut next = record.clone();
        next.state = state;
        next.reason = reason;
        for _ in 0..TRIES {
            if let Some(written) = follow::swap(&*self.store, &self.base, generation, &next)? {
                return Ok(Some(written));
            }
            let Some((held, at)) = follow::read(&*self.store, &self.base, &next.follower)? else {
                return Ok(None);
            };
            if !rewritable(&held, record) {
                return Ok(None);
            }
            generation = at;
        }
        Err("the record kept changing".to_owned())
    }
}

/// Whether `held` is the follow `record` is and, in its first copy, run by
/// the same process: a first copy a bucket server took over names that
/// server and when it claimed it, which fences every earlier run, one in
/// the same process too. A syncing follow is the same whoever copied it
/// first.
pub(super) fn same_run(held: &Follow, record: &Follow) -> bool {
    held.follower_uuid == record.follower_uuid
        && held.started_millis == record.started_millis
        && (record.state != State::Bootstrapping
            || (held.node == record.node
                && held.ephemeral == record.ephemeral
                && held.claimed_millis == record.claimed_millis))
}

/// Whether `held`, read after a conflict, may be rewritten from `record`:
/// the same run, active, and still in the state `record` was read in, so a
/// first copy moves its record from `bootstrapping` only.
fn rewritable(held: &Follow, record: &Follow) -> bool {
    held.state.is_active() && held.state == record.state && same_run(held, record)
}

/// Notes a first copy as running in its process while it lives.
struct Running<'a>(&'a ReplicationService, &'a str);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.first_running(self.1, false);
    }
}

#[cfg(test)]
mod tests {
    use super::{rewritable, same_run};
    use crate::writer::migrate::follow::{Follow, State};

    #[test]
    fn a_first_copy_taken_over_is_no_longer_its_starter_s_run() {
        let starter = Follow {
            follower: "copy".into(),
            follower_uuid: "Fu".into(),
            leader_alias: "east".into(),
            leader_index: "logs".into(),
            leader_uuid: "Lu".into(),
            leader_bucket: None,
            shards: 1,
            state: State::Bootstrapping,
            reason: None,
            started_millis: 1,
            node: Some("n1".into()),
            ephemeral: Some("e1".into()),
            claimed_millis: None,
        };
        assert!(same_run(&starter, &starter));
        let taken = Follow {
            ephemeral: Some("e2".into()),
            ..starter.clone()
        };
        assert!(!same_run(&taken, &starter));
        let restarted = Follow {
            started_millis: 2,
            ..starter.clone()
        };
        assert!(!same_run(&restarted, &starter));
        let reclaimed = Follow {
            claimed_millis: Some(9),
            ..starter.clone()
        };
        assert!(!same_run(&reclaimed, &starter));
        // Syncing, the follow is the same whoever copied it first.
        let syncing = Follow {
            state: State::Syncing,
            ..starter.clone()
        };
        let rewritten = Follow {
            node: None,
            ephemeral: None,
            ..syncing.clone()
        };
        assert!(same_run(&rewritten, &syncing));
    }

    #[test]
    fn a_first_copy_rewrites_its_record_from_bootstrapping_only() {
        let starter = Follow {
            follower: "copy".into(),
            follower_uuid: "Fu".into(),
            leader_alias: "east".into(),
            leader_index: "logs".into(),
            leader_uuid: "Lu".into(),
            leader_bucket: None,
            shards: 1,
            state: State::Bootstrapping,
            reason: None,
            started_millis: 1,
            node: Some("n1".into()),
            ephemeral: Some("e1".into()),
            claimed_millis: None,
        };
        assert!(rewritable(&starter, &starter));
        for state in [State::Syncing, State::Stopped, State::Failed] {
            let moved = Follow {
                state,
                ..starter.clone()
            };
            assert!(!rewritable(&moved, &starter), "{state:?}");
        }
        let taken = Follow {
            ephemeral: Some("e2".into()),
            ..starter.clone()
        };
        assert!(!rewritable(&taken, &starter));
    }
}
