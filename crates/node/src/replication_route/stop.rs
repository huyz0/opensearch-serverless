//! `POST /_plugins/_replication/{index}/_stop` (`docs/specs/replication`
//! AC-12): ends a follow and hands its follower to writers.
//!
//! In order: the record is written `stopped`, so a step that reads it
//! after does not land; each follower manifest is swapped to its own bytes,
//! so a step that read it before conflicts; each shard head is raised,
//! unowned, to the manifest's term, so a writer takes the shard past every
//! landed term; the write block is lifted; the registry entry is marked
//! final. A stop asked again finishes what an interrupted one left.
//!
//! Cost: one GET of the record and one swap; one GET of the follower's
//! name; for each shard one GET and one swap of the manifest and one GET
//! and at most one write of the head; the settings update's; the entry's
//! page walk and write.

use oss_cluster::heads::raise_unowned;
use oss_format::ShardRef;
use oss_rest::{JSON, Request, Response, RestError};

use super::{ReplicationService, not_following, refuse, unavailable};
use crate::writer::migrate::bucket;
use crate::writer::migrate::follow::{self, Follow, State};

/// The most a follower commit register holds, as the writer reads it.
pub(super) const MANIFEST_BYTES: usize = 4 << 20;
/// The tries at a register another write moved first.
const TRIES: usize = 4;

impl ReplicationService {
    pub(super) fn stop(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.enabled()?;
        let index = Self::follower(req)?;
        self.end(req, &index)?;
        resp.send(200, JSON, br#"{"acknowledged":true}"#)
    }

    /// Ends the follow into `index` and hands the follower to writers.
    pub(super) fn end(&self, req: &mut Request<'_>, index: &str) -> Result<(), RestError> {
        let record = self.write_stopped(index)?;
        // The bucket's server drops the follow at once, not at its next read.
        self.nudge_server(index);
        if self.indices.held_uuid(req.body(), index)?.as_deref()
            == Some(record.follower_uuid.as_str())
        {
            req.body().reserve(MANIFEST_BYTES)?;
            // ALLOC: one register buffer a stop, reserved above.
            let mut buf = vec![0u8; MANIFEST_BYTES];
            for shard in 0..record.shards {
                self.hand_over(&record, shard, &mut buf)?;
            }
            // The writers that take the shards sweep them from now on.
            self.role.follow_ended(&record.follower_uuid);
            req.body().reserve(self.settings.lift_bytes())?;
            self.settings
                .lift_write_block_of(index, &record.follower_uuid)
                .map_err(unavailable)?;
        }
        let count = self.bucket_count().map_err(unavailable)?;
        bucket::mark_final(
            &*self.store,
            &bucket::replications(&self.base),
            count,
            index,
            record.started_millis,
        )
        .map_err(unavailable)?;
        Ok(())
    }

    /// The follow into `index`, written stopped unless it ended already.
    pub(super) fn write_stopped(&self, index: &str) -> Result<Follow, RestError> {
        for _ in 0..TRIES {
            let Some((mut record, generation)) =
                follow::read(&*self.store, &self.base, index).map_err(unavailable)?
            else {
                return Err(not_following(index));
            };
            // A failed follow is stopped too, keeping its reason: only a
            // stopped one has had its heads raised and may be written.
            if record.state == State::Stopped {
                return Ok(record);
            }
            record.state = State::Stopped;
            if follow::swap(&*self.store, &self.base, generation, &record)
                .map_err(unavailable)?
                .is_some()
            {
                return Ok(record);
            }
        }
        Err(kept_changing(index))
    }

    /// Fences `shard` of the follower against a step in flight and raises
    /// its head past the manifest's term.
    fn hand_over(&self, record: &Follow, shard: u32, buf: &mut [u8]) -> Result<(), RestError> {
        match self.fence(record, shard, buf)? {
            Fenced::Term(term) => self.raise(record, shard, term),
            Fenced::Absent => self.raise(record, shard, 1),
            Fenced::Written => Ok(()),
        }
    }

    /// Swaps `shard`'s follower manifest to its own bytes, so a step that
    /// read it before conflicts: the term to raise its head to, `Absent`
    /// when nothing landed, or `Written` when a writer published it.
    pub(super) fn fence(
        &self,
        record: &Follow,
        shard: u32,
        buf: &mut [u8],
    ) -> Result<Fenced, RestError> {
        let at = ShardRef {
            index: &record.follower,
            uuid: &record.follower_uuid,
            shard,
        };
        let key = at
            .manifest_key(&self.base)
            .map_err(|e| unavailable(e.to_string()))?;
        for _ in 0..TRIES {
            // No manifest: nothing landed, and a first create in flight takes
            // itself back once it reads the record. The head is still raised
            // past term 1, where such a create copies.
            let Some(read) = self.shards.read(&key, buf).map_err(unavailable)? else {
                return Ok(Fenced::Absent);
            };
            let value = buf.get(..read.len).unwrap_or_default();
            let commit =
                oss_format::CommitManifest::parse(value).map_err(|e| unavailable(e.to_string()))?;
            // A manifest a writer published: a writer took the shard past
            // the follow, so an earlier stop handed it over already.
            if commit.writer.is_some() {
                return Ok(Fenced::Written);
            }
            let moved = self
                .shards
                .swap(&key, read.generation, value)
                .map_err(unavailable)?;
            if let oss_blob::SwapOutcome::Conflict(_) = moved {
                continue;
            }
            // One past the manifest's term: the term a step in flight copies
            // into, so a writer takes the shard above both.
            let term = i64::try_from(commit.term)
                .unwrap_or(i64::MAX)
                .saturating_add(1);
            return Ok(Fenced::Term(term));
        }
        Err(kept_changing(&record.follower))
    }
}

/// What a fence of a follower shard found.
pub(super) enum Fenced {
    /// Fenced: its head goes to this term.
    Term(i64),
    /// No manifest: nothing landed, and a first create in flight takes
    /// itself back once it reads the record; its head goes past term 1.
    Absent,
    /// A writer published it: an earlier stop handed it over already.
    Written,
}

impl ReplicationService {
    /// Raises the follower shard's head, unowned, to at least `term`.
    fn raise(&self, record: &Follow, shard: u32, term: i64) -> Result<(), RestError> {
        let raised = raise_unowned(
            &*self.shards,
            &self.base,
            (&record.follower, shard, &record.follower_uuid),
            term,
        );
        match raised {
            Ok(()) => Ok(()),
            Err(oss_cluster::ClusterError::Contended) => Err(refuse(
                409,
                "replication_exception",
                // ALLOC: error path; one message.
                format!(
                    "shard [{shard}] of [{}] is held by a writer and is not handed over",
                    record.follower
                ),
            )),
            Err(e) => Err(unavailable(e.to_string())),
        }
    }
}

fn kept_changing(index: &str) -> RestError {
    refuse(
        409,
        "version_conflict_engine_exception",
        // ALLOC: error path; one message.
        format!("the replication of [{index}] kept changing"),
    )
}
