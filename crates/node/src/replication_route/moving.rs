//! The target's side of a slot move (`docs/specs/serverless-clusters`
//! AC-32, AC-33), on routes that no slot divert places, since the name they
//! carry is in a slot another cluster still owns:
//!
//! - `POST /_serverless/slot_moves/_follow?index=<name>&remote=<alias>`
//!   starts the follow of index `<name>` in remote `<alias>` into the same
//!   name here, while this cluster's map moves the name's slot to it. The
//!   follower is created with the leader's settings and mapping, and the
//!   place check lets a name in a slot moving here be created; every other
//!   create there is still refused until the move ends.
//! - `POST /_serverless/slot_moves/_land?index=<name>`: once the slot is
//!   frozen, the follow's first copy ended and the source sealed every
//!   shard of the index, writes the follow stopped, fences each follower
//!   manifest so no step in flight lands after it, then steps each shard
//!   until a step finds nothing more with the seal seen before and after
//!   it, and hands the follower to writers as `_stop` does. A shard not
//!   sealed yet answers 503, with nothing written. Asked again after a stop
//!   and before the flip, it lands what is left and finishes the stop; a
//!   shard a writer already published is left as it is.
//!
//! Cost of a land: the record's GET and the remote's settings GET; per
//! shard one seal GET (its head, or its bucket's manifest for a member)
//! before anything is written, the fence's GET and swap, and per step one
//! seal GET after it and the step's (one GET of each commit register, the
//! changed files' copies, one swap when it lands): two steps for a shard
//! that landed, one for one already up to date; then the stop's.

use std::sync::Arc;

use oss_meta::{CopyBuffers, FollowCopy, Followed, RestoreError};
use oss_rest::{JSON, Request, Response, RestError};

use super::stop::Fenced;
use super::{ReplicationService, not_following, refuse, unavailable};
use crate::writer::migrate::follow::{self, Follow, State};

/// Whether a leader shard is sealed, read into the buffer given.
type SealedOf<'a> = dyn Fn(u32, &mut [u8]) -> Result<bool, RestError> + 'a;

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
        self.copy_held(req, &record)?;
        match record.state {
            State::Syncing | State::Stopped => self.land_shards(req, &record)?,
            State::Bootstrapping => {
                return Err(refuse(
                    409,
                    "illegal_state_exception",
                    // ALLOC: error path; one message.
                    format!("the first copy into [{index}] still runs; land once its follow syncs"),
                ));
            }
            State::Paused => {
                return Err(refuse(
                    409,
                    "illegal_state_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "the follow into [{index}] is paused ({}); resume it, and land once it syncs",
                        record.reason.as_deref().unwrap_or("no reason")
                    ),
                ));
            }
            State::Failed => {
                return Err(refuse(
                    409,
                    "illegal_state_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "the follow into [{index}] failed ({}); the move is to be called off",
                        record.reason.as_deref().unwrap_or("no reason")
                    ),
                ));
            }
        }
        self.end(req, &index)?;
        // A drop between the check and the stop leaves no copy to flip to.
        self.copy_held(req, &record)?;
        resp.send(200, JSON, br#"{"acknowledged":true}"#)
    }

    /// Refuses 409 unless the follower `record` made is still the index of
    /// its name here: a copy a drop deleted is never landed.
    fn copy_held(&self, req: &mut Request<'_>, record: &Follow) -> Result<(), RestError> {
        let held = self.indices.held_uuid(req.body(), &record.follower)?;
        if held.as_deref() == Some(record.follower_uuid.as_str()) {
            return Ok(());
        }
        Err(refuse(
            409,
            "illegal_state_exception",
            // ALLOC: error path; one message.
            format!(
                "the copy the follow made of [{}] is gone; call the move off",
                record.follower
            ),
        ))
    }

    /// Lands each shard of `record`'s follower at its leader's last
    /// commit: refused 503, with nothing written, while any leader shard
    /// is not sealed. The follow is written stopped and each follower
    /// manifest fenced first, so no other step lands after the land.
    fn land_shards(&self, req: &mut Request<'_>, record: &Follow) -> Result<(), RestError> {
        if !self.role.lease_standing() {
            return Err(unavailable("this node's lease does not stand; retry"));
        }
        let (remote, leader_base) = self.remote(&record.leader_alias)?;
        let copy = FollowCopy::new(
            Arc::new(remote),
            &leader_base,
            Arc::clone(&self.store),
            &self.base,
        )
        .with_state(Arc::clone(&self.shards))
        .with_leader_bucket(record.leader_bucket.as_deref());
        let held = COPY_BYTES.saturating_mul(2).saturating_add(REGISTER_BYTES);
        req.body().reserve(held)?;
        // ALLOC: two copy buffers and one register buffer a land, reserved above.
        let (mut read, mut write) = (vec![0u8; COPY_BYTES], vec![0u8; COPY_BYTES]);
        // ALLOC: as above.
        let mut register = vec![0u8; REGISTER_BYTES];
        let sealed = |shard: u32, register: &mut [u8]| {
            let leader = (
                record.leader_index.as_str(),
                record.leader_uuid.as_str(),
                shard,
            );
            let head =
                oss_cluster::heads::shard_head_key(&leader_base, &record.leader_index, shard);
            copy.leader_sealed(leader, &head, register)
                .map_err(|e| unavailable(e.to_string()))
        };
        let mut unsealed = (0u32, None);
        for shard in 0..record.shards {
            if !sealed(shard, &mut register)? {
                unsealed.0 = unsealed.0.saturating_add(1);
                unsealed.1.get_or_insert(shard);
            }
        }
        if let (count, Some(first)) = unsealed {
            return Err(refuse(
                503,
                "serverless_slot_unsealed_exception",
                // ALLOC: error path; one message.
                format!(
                    "[{count}] shards of [{}] are not sealed yet, shard [{first}] first; seal them on the source and retry",
                    record.leader_index
                ),
            ));
        }
        // No step of the stream or of a first copy lands after this: each
        // asks the record before it swaps, and one that asked before swaps
        // over a manifest the fence moved.
        self.write_stopped(&record.follower)?;
        let mut buffers = CopyBuffers {
            read: &mut read,
            write: &mut write,
        };
        let again = record.state == State::Stopped;
        for shard in 0..record.shards {
            if again && self.follower_held(record, shard)? {
                return Err(handed(record, shard));
            }
            if let Fenced::Written = self.fence(record, shard, &mut register)? {
                // A writer published it: refused unless nothing was to land.
                self.check_written(&copy, record, shard, (&mut register, &mut buffers))?;
                continue;
            }
            self.land_fenced(&copy, record, shard, &sealed, (&mut register, &mut buffers))?;
        }
        req.body().release(held);
        Ok(())
    }

    /// Lands `shard`, then fences it again: a first create in flight that
    /// asked the record before it was stopped takes its manifest back once
    /// it reads it after, so a manifest the land found but did not write
    /// may be gone; the fence's swap keeps it, or finds it gone, and the
    /// shard is landed again.
    fn land_fenced(
        &self,
        copy: &FollowCopy,
        record: &Follow,
        shard: u32,
        sealed: &SealedOf<'_>,
        (register, buffers): (&mut [u8], &mut CopyBuffers<'_>),
    ) -> Result<(), RestError> {
        for _ in 0..TRIES {
            let committed = self.land_one(copy, record, shard, sealed, (register, buffers))?;
            match self.fence(record, shard, register)? {
                Fenced::Absent if committed => {}
                _ => return Ok(()),
            }
        }
        Err(kept_changing(record, shard))
    }

    /// Whether a writer holds `shard` of the follower: a land asked again
    /// after a stop never steps under one.
    fn follower_held(&self, record: &Follow, shard: u32) -> Result<bool, RestError> {
        let key = oss_cluster::heads::shard_head_key(&self.base, &record.follower, shard);
        let mut buf = [0u8; oss_format::MAX_SHARD_HEAD_BYTES];
        let Some(read) = self.shards.read(&key, &mut buf).map_err(unavailable)? else {
            return Ok(false);
        };
        let head = oss_format::ShardHead::parse(buf.get(..read.len).unwrap_or_default())
            .map_err(|e| unavailable(e.to_string()))?;
        Ok(head.owner_node_id.is_some())
    }

    /// Refuses `shard`, which a writer published, unless the leader has no
    /// commit to land: a writer's manifest is never read as a copy of the
    /// leader's, and a stop that was not a land's may have handed it over
    /// short of it.
    fn check_written(
        &self,
        copy: &FollowCopy,
        record: &Follow,
        shard: u32,
        (register, buffers): (&mut [u8], &mut CopyBuffers<'_>),
    ) -> Result<(), RestError> {
        let step = copy.follow_shard(
            (&record.leader_index, &record.leader_uuid, shard),
            (&record.follower, &record.follower_uuid, shard),
            register,
            buffers,
            &|| true,
            &|| false,
        );
        match step {
            Ok(Followed::Unchanged { .. } | Followed::NoCommit) => Ok(()),
            Err(RestoreError::Blob(e)) => Err(unavailable(e.to_string())),
            _ => Err(handed(record, shard)),
        }
    }

    /// Steps `shard` until a step after a seal was seen finds nothing to
    /// land and the seal holds after it: the follower then names the
    /// commit the leader still holds sealed, its last. Whether the leader
    /// has a commit.
    fn land_one(
        &self,
        copy: &FollowCopy,
        record: &Follow,
        shard: u32,
        sealed: &SealedOf<'_>,
        (register, buffers): (&mut [u8], &mut CopyBuffers<'_>),
    ) -> Result<bool, RestError> {
        for _ in 0..TRIES {
            if !self.role.lease_standing() {
                return Err(unavailable("this node's lease does not stand; retry"));
            }
            let step = copy.follow_shard(
                (&record.leader_index, &record.leader_uuid, shard),
                (&record.follower, &record.follower_uuid, shard),
                register,
                buffers,
                &|| false,
                &|| true,
            );
            let settled = match step {
                Ok(Followed::Landed { term, manifest, .. }) => {
                    let (name, uuid) = (&record.follower, &record.follower_uuid);
                    self.role.follow_landed(name, uuid, shard, term);
                    self.role.follow_published(name, uuid, shard, &manifest);
                    None
                }
                Ok(Followed::NoCommit) => Some(false),
                Ok(_) => Some(true),
                Err(RestoreError::Conflict { .. }) => None,
                Err(e) => return Err(unavailable(e.to_string())),
            };
            if !sealed(shard, register)? {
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
            if let Some(committed) = settled {
                return Ok(committed);
            }
        }
        Err(kept_changing(record, shard))
    }
}

/// `shard` of `record`'s follower moved under every try.
fn kept_changing(record: &Follow, shard: u32) -> RestError {
    refuse(
        409,
        "version_conflict_engine_exception",
        // ALLOC: error path; one message.
        format!("shard [{shard}] of [{}] kept changing", record.follower),
    )
}

/// `shard` of `record`'s follower was handed to writers short of the
/// leader's sealed commit, or is held by one.
fn handed(record: &Follow, shard: u32) -> RestError {
    refuse(
        409,
        "illegal_state_exception",
        // ALLOC: error path; one message.
        format!(
            "shard [{shard}] of [{}] was handed to writers before it landed; the move is to be called off",
            record.follower
        ),
    )
}

/// The settings a move's follower is created with: the leader's as its
/// record holds them, but for the marks a copy never keeps (a follower's,
/// the slot seal) and the write block the follower sets itself. A key a
/// create does not take refuses the follow (501), so nothing is dropped
/// silently.
pub(super) fn carried(settings: &[u8]) -> Result<Vec<(String, Option<String>)>, RestError> {
    if settings.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    let parsed = oss_format::ClusterSettings::parse(settings).map_err(|e| {
        refuse(
            501,
            "unsupported_index_option",
            // ALLOC: error path; one message.
            format!("the leader's settings do not read ({e}); the index cannot move yet"),
        )
    })?;
    let dropped = [
        oss_writer::bulk::FOLLOWER_KEY,
        oss_format::SLOT_SEALED_KEY,
        oss_format::SEALED_BY_MOVE_KEY,
        "index.blocks.write",
        // A create writes it beside `index.number_of_routing_shards`.
        oss_format::SHARED_ROUTING_SHARDS,
    ];
    // ALLOC: one entry a leader setting, bounded by its record.
    let mut out = Vec::with_capacity(parsed.settings().len());
    for (key, value) in parsed.settings() {
        if dropped.contains(&key.as_str()) {
            continue;
        }
        match value {
            // ALLOC: one key and value a leader setting.
            oss_format::Setting::Value(v) => out.push((key.clone(), Some(v.clone()))),
            // A create takes a list as the JSON array it was given.
            oss_format::Setting::List(items) => {
                // ALLOC: one array's text a list setting, bounded by its record.
                let mut array = String::from("[");
                for (at, item) in items.iter().enumerate() {
                    if at > 0 {
                        array.push(',');
                    }
                    oss_doc::mapping::json::write_str(&mut array, item);
                }
                array.push(']');
                // ALLOC: one key a list setting.
                out.push((key.clone(), Some(array)));
            }
        }
    }
    Ok(out)
}

/// The index the query names, a valid index name: a data stream's backing
/// index too, which a move takes as the source made it.
pub(super) fn named(req: &Request<'_>) -> Result<String, RestError> {
    let index = req
        .param("index")
        .ok_or_else(|| RestError::illegal_argument("[index] names the index that moves"))?
        // ALLOC: one name a request.
        .into_owned();
    oss_coordinator::indices::admin::check_name(&index, false)
        .map_err(|r| refuse(r.status, r.kind, r.reason))?;
    Ok(index)
}

/// The refusal of a move's follow of `index`, whose slot does not move here.
pub(super) fn not_arriving(index: &str) -> RestError {
    refuse(
        409,
        "illegal_state_exception",
        // ALLOC: error path; one message.
        format!(
            "[{index}] is not in a slot moving to this cluster, as this node's map reads; a move's follow starts once the map names this cluster its target"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::carried;

    #[test]
    fn a_moves_follower_keeps_the_leaders_settings_but_the_copy_marks() {
        let leader = br#"{"index.refresh_interval":"7s","index.blocks.write":"true","index.serverless.slot_sealed":"true","index.serverless.sealed_by_move":"0-9-b-3-17","index.plugins.replication.follower.leader_index":"east:x","index.number_of_routing_shards":"4","index.serverless.routing.shards":"4","index.analysis.analyzer.lower.filter":["lowercase","a\"b"]}"#;
        let kept = carried(leader).expect("carried");
        let keys: Vec<&str> = kept.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "index.analysis.analyzer.lower.filter",
                "index.number_of_routing_shards",
                "index.refresh_interval"
            ]
        );
        assert_eq!(kept[0].1.as_deref(), Some(r#"["lowercase","a\"b"]"#));
        assert!(carried(b"").expect("none").is_empty());
        assert!(carried(b"  ").expect("none").is_empty());
    }

    #[test]
    fn settings_that_do_not_read_refuse_the_follow() {
        let refused = carried(b"{not json").expect_err("refused");
        assert_eq!(refused.status(), 501);
    }
}
