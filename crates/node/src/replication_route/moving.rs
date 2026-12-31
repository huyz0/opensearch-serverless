//! The target's side of a slot move (`docs/specs/serverless-clusters`
//! AC-32, AC-33), on routes that no slot divert places, since the name they
//! carry is in a slot another cluster still owns:
//!
//! - `POST /_serverless/slot_moves/_follow?index=<name>&remote=<alias>`
//!   starts the follow of index `<name>` in remote `<alias>` into the same
//!   name here, while this cluster's map moves the name's slot to it. The
//!   follower is created as any follower is, except that the place check
//!   lets a name in a slot moving here be created; every other create there
//!   is still refused until the move ends.
//! - `POST /_serverless/slot_moves/_land?index=<name>`: once the slot is
//!   frozen and the source sealed every shard of the index, lands each
//!   shard's last commit, read after its seal was seen, and stops the
//!   follow, handing the follower to writers. A shard not sealed yet
//!   answers 503, and nothing is stopped. Asked again after the stop,
//!   finishes what an interrupted stop left.
//!
//! Cost of a land: the record's GET; per shard one GET of the leader's
//! seal (its head, or its bucket's manifest for a member) before the step
//! and one after it, and the step's (one GET of each commit register, the
//! changed files' copies, one swap); then the stop's.

use std::sync::Arc;

use oss_meta::{CopyBuffers, FollowCopy, Followed, RestoreError};
use oss_rest::{JSON, Request, Response, RestError};

use super::{ReplicationService, not_following, refuse, unavailable};
use crate::writer::migrate::follow::{self, Follow, State};

/// The query parameters the routes take.
pub(super) const PARAMS: &[&str] = &["index", "remote"];

/// The bytes of each copy buffer of a land.
const COPY_BYTES: usize = 1 << 20;
/// The most a commit register or a seal's register holds, as a step reads it.
const REGISTER_BYTES: usize = 4 << 20;
/// The tries at a shard another step moved first.
const TRIES: usize = 4;

impl ReplicationService {
    /// `POST /_serverless/slot_moves/_follow`.
    pub(super) fn follow_move(
        self: &Arc<Self>,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.enabled()?;
        let index = named(req)?;
        let alias = req
            .param("remote")
            .ok_or_else(|| RestError::illegal_argument("[remote] names the source's remote"))?
            // ALLOC: one alias a start.
            .into_owned();
        if self.live.arriving(&index).is_none() {
            return Err(not_arriving(&index));
        }
        // ALLOC: one name a start, the leader's and the follower's alike.
        let leader = index.clone();
        self.begin(req, index, (alias, leader), true)?;
        resp.send(200, JSON, br#"{"acknowledged":true}"#)
    }

    /// `POST /_serverless/slot_moves/_land`.
    pub(super) fn land(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.enabled()?;
        let index = named(req)?;
        if self.live.arriving(&index) != Some(true) {
            return Err(refuse(
                409,
                "illegal_state_exception",
                // ALLOC: error path; one message.
                format!(
                    "[{index}] is not in a slot frozen moving to this cluster, as this node's map reads; freeze the move first"
                ),
            ));
        }
        let Some((record, _)) =
            follow::read(&*self.store, &self.base, &index).map_err(unavailable)?
        else {
            return Err(not_following(&index));
        };
        match record.state {
            State::Stopped => {}
            State::Failed => {
                return Err(refuse(
                    409,
                    "illegal_state_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "the follow into [{index}] failed ({}); start the move's follow again",
                        record.reason.as_deref().unwrap_or("no reason")
                    ),
                ));
            }
            State::Bootstrapping | State::Syncing => self.land_shards(req, &record)?,
        }
        self.end(req, &index)?;
        resp.send(200, JSON, br#"{"acknowledged":true}"#)
    }

    /// Lands each shard of `record`'s follower at its leader's last
    /// commit: refused 503, with nothing stopped, while any leader shard is
    /// not sealed.
    fn land_shards(&self, req: &mut Request<'_>, record: &Follow) -> Result<(), RestError> {
        let (remote, leader_base) = self.remote(&record.leader_alias)?;
        let copy = FollowCopy::new(
            Arc::new(remote),
            &leader_base,
            Arc::clone(&self.store),
            &self.base,
        )
        .with_state(Arc::clone(&self.shards))
        .with_leader_bucket(record.leader_bucket.as_deref());
        req.body()
            .reserve(COPY_BYTES.saturating_mul(2).saturating_add(REGISTER_BYTES))?;
        // ALLOC: two copy buffers and one register buffer a land, reserved above.
        let (mut read, mut write) = (vec![0u8; COPY_BYTES], vec![0u8; COPY_BYTES]);
        // ALLOC: as above.
        let mut register = vec![0u8; REGISTER_BYTES];
        let mut buffers = CopyBuffers {
            read: &mut read,
            write: &mut write,
        };
        let mut unsealed = 0u32;
        let mut first = None;
        for shard in 0..record.shards {
            let leader = (record.leader_index.as_str(), record.leader_uuid.as_str(), shard);
            let head = oss_cluster::heads::shard_head_key(&leader_base, &record.leader_index, shard);
            if !copy
                .leader_sealed(leader, &head, &mut register)
                .map_err(|e| unavailable(e.to_string()))?
            {
                unsealed = unsealed.saturating_add(1);
                first.get_or_insert(shard);
                continue;
            }
            self.land_one(&copy, record, shard, (&mut register, &mut buffers))?;
            if !copy
                .leader_sealed(leader, &head, &mut register)
                .map_err(|e| unavailable(e.to_string()))?
            {
                return Err(refuse(
                    409,
                    "illegal_state_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "the seal of shard [{shard}] of [{}] was lifted while it landed; the move was called off",
                        record.leader_index
                    ),
                ));
            }
        }
        match first {
            None => Ok(()),
            Some(shard) => Err(refuse(
                503,
                "serverless_slot_unsealed_exception",
                // ALLOC: error path; one message.
                format!(
                    "[{unsealed}] shards of [{}] are not sealed yet, shard [{shard}] first; seal them on the source and retry",
                    record.leader_index
                ),
            )),
        }
    }

    /// One step of `shard`, read after its seal was seen: the leader's
    /// commit it reads is the shard's last.
    fn land_one(
        &self,
        copy: &FollowCopy,
        record: &Follow,
        shard: u32,
        (register, buffers): (&mut [u8], &mut CopyBuffers<'_>),
    ) -> Result<(), RestError> {
        let following = || self.still_following(record).unwrap_or(false);
        for _ in 0..TRIES {
            let step = copy.follow_shard(
                (&record.leader_index, &record.leader_uuid, shard),
                (&record.follower, &record.follower_uuid, shard),
                register,
                buffers,
                &|| false,
                &following,
            );
            match step {
                Ok(Followed::Landed { term, manifest, .. }) => {
                    let (name, uuid) = (&record.follower, &record.follower_uuid);
                    self.role.follow_landed(name, uuid, shard, term);
                    self.role.follow_published(name, uuid, shard, &manifest);
                    return Ok(());
                }
                Ok(_) => return Ok(()),
                // Another step landed first: the next reads what it left.
                Err(RestoreError::Conflict { .. }) => {}
                Err(RestoreError::Cancelled) => {
                    return Err(refuse(
                        409,
                        "illegal_state_exception",
                        // ALLOC: error path; one message.
                        format!("the follow into [{}] ended while it landed", record.follower),
                    ));
                }
                Err(e) => return Err(unavailable(e.to_string())),
            }
        }
        Err(refuse(
            409,
            "version_conflict_engine_exception",
            // ALLOC: error path; one message.
            format!("shard [{shard}] of [{}] kept changing", record.follower),
        ))
    }
}

/// The index the query names, a valid index name.
fn named(req: &Request<'_>) -> Result<String, RestError> {
    let index = req
        .param("index")
        .ok_or_else(|| RestError::illegal_argument("[index] names the index that moves"))?
        // ALLOC: one name a request.
        .into_owned();
    oss_coordinator::indices::admin::check_name(&index, true)
        .map_err(|r| refuse(r.status, r.kind, r.reason))?;
    Ok(index)
}

/// The refusal of a move's follow of `index`, whose slot does not move here.
fn not_arriving(index: &str) -> RestError {
    refuse(
        409,
        "illegal_state_exception",
        // ALLOC: error path; one message.
        format!(
            "[{index}] is not in a slot moving to this cluster, as this node's map reads; a move's follow starts once the map names this cluster its target"
        ),
    )
}
