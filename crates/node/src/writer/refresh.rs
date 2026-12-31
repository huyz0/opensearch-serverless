//! A refresh: the engine's writes become visible, and where the role
//! publishes, the commit that holds them is published before it returns, so
//! a reader that asks afterwards finds them.

use oss_writer::bulk::{IndexInfo, Owner};

use std::sync::{Arc, Mutex};

use oss_writer::publish::{PublishError, Published};

use super::OpenRefused;
use super::publishing::Key;
use super::slot::ShardSlot;
use super::{Publishing, RefreshFailure, WriterRole, lock};

impl WriterRole {
    /// Refreshes a shard on this node when it holds it, and otherwise asks
    /// the node that owns it to.
    ///
    /// # Errors
    ///
    /// As [`WriterRole::refresh`], or the owner not answering.
    pub fn refresh_owned(&self, index: &IndexInfo, shard: u32) -> Result<(), String> {
        self.refresh_owned_outcome(index, shard)
            .map_err(RefreshFailure::into_message)
    }

    pub(crate) fn refresh_owned_outcome(
        &self,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<(), RefreshFailure> {
        match self.owner(index, shard) {
            Owner::Local => self.refresh_outcome(index, shard),
            Owner::Node(node) => {
                let done = self.routes.refresh_remote_outcome(&node, index, shard);
                if done.is_err() {
                    self.unsteer(&index.uuid, shard);
                }
                done
            }
        }
    }

    /// Refreshes a shard held here and, where the role publishes, publishes
    /// its commit now.
    ///
    /// # Errors
    ///
    /// The shard not held, or the engine's or the publish's.
    pub fn refresh(&self, index: &IndexInfo, shard: u32) -> Result<(), String> {
        self.refresh_outcome(index, shard)
            .map_err(RefreshFailure::into_message)
    }

    fn refresh_outcome(&self, index: &IndexInfo, shard: u32) -> Result<(), RefreshFailure> {
        let slot = match self.slot(&index.uuid, shard) {
            Some(slot) => slot,
            None if self.asleep(&index.uuid, shard) => {
                // Everything it took is in a published commit.
                return Ok(());
            }
            // A follower takes no writes: what it holds is published.
            None if index.write_block == oss_writer::bulk::WriteBlock::Following => {
                return Ok(());
            }
            // Asked as the owner of a shard it has not opened: the writes
            // acknowledged for it are in the node logs, and opening it, as a
            // write would, replays them before the refresh.
            None => match self.slot_or_open(index, shard) {
                Ok(slot) => slot,
                Err(OpenRefused {
                    holder: Some(holder),
                    ..
                }) => {
                    // A live node holds it: the refresh goes where a write
                    // would have, and the next call finds it.
                    self.learn_holder(index, shard, &holder);
                    let done = self.routes.refresh_remote_outcome(&holder, index, shard);
                    if done.is_err() {
                        lock(&self.redirects).remove(&(index.uuid.clone(), shard));
                    }
                    return done;
                }
                Err(refused) => return Err(RefreshFailure::Failed(refused.reason)),
            },
        };
        self.refresh_slot(index, shard, &slot)
    }

    /// Refreshes a shard only where this node holds it open now, and
    /// publishes its commit as [`WriterRole::refresh`] does; never opens,
    /// wakes or redirects it. Whether it was held.
    ///
    /// # Errors
    ///
    /// The engine's or the publish's.
    pub fn refresh_held(&self, index: &IndexInfo, shard: u32) -> Result<bool, String> {
        let Some(slot) = self.slot(&index.uuid, shard) else {
            return Ok(false);
        };
        self.refresh_slot(index, shard, &slot)
            .map(|()| true)
            .map_err(RefreshFailure::into_message)
    }

    fn refresh_slot(
        &self,
        index: &IndexInfo,
        shard: u32,
        slot: &Arc<Mutex<ShardSlot>>,
    ) -> Result<(), RefreshFailure> {
        let (committed, max_seq_no, tail_searchable) = {
            let mut held = lock(slot);
            (
                held.refresh().map_err(RefreshFailure::Failed)?,
                // ACKED: the raw mark is at least the acknowledged one, so a write
                // still in flight only makes the shard look unpublished, and the
                // skip below then errs toward publishing.
                held.max_seq_no(),
                held.tail_searchable(),
            )
        };
        let Some(publishing) = &self.publishing else {
            return Ok(());
        };
        // ALLOC: one key a refresh.
        let key = (index.uuid.clone(), shard);
        if !committed && max_seq_no >= 0 && !publishing.unpublished(&key, max_seq_no) {
            // No new commit, and a published one holds every write: nothing
            // to upload, and readers already see them. A commit of a merge
            // alone is still published.
            return Ok(());
        }
        let visibility = self.refresh_visibility();
        // Keep the visibility wait and its grant revocation even when the
        // current vector storage requires a published commit afterwards.
        if visibility.waits() {
            // Outside the shard lock: the wait is for readers, and writes
            // go on meanwhile.
            let confirmed = self
                .tail
                .get()
                .is_some_and(|sink| sink.await_visible(&index.uuid, shard, visibility.grants()));
            if confirmed && tail_searchable {
                if let Some(t) = self.tail.get() {
                    t.refreshed(true);
                }
                return Ok(());
            }
        }
        if let Some(t) = self.tail.get() {
            t.refreshed(false);
        }
        let done = self
            .publish_shard(publishing, &key, &index.name, slot, false)
            .map_err(RefreshFailure::Failed)?;
        if let Some((done, max_seq_no)) = done {
            self.staged(&index.uuid, shard, &done.manifest);
            self.offer_split(&index.name, &index.uuid, shard, &done.manifest);
            // A register write holds the records, so the tail lets them go
            // and a later refresh is not made to publish for them again.
            if !done.staged
                && let Some(t) = self.tail.get()
            {
                t.published(&index.uuid, shard, max_seq_no);
            }
        }
        Ok(())
    }

    /// The node's `serverless_tail` stats section: `None` without a tail.
    #[must_use]
    pub fn tail_stats_json(&self) -> Option<String> {
        self.tail.get().and_then(|t| t.stats_json())
    }

    /// Publishes the commit of `slot`, when `only_if_due` only if the lazy
    /// policy says it is due and the shard is not released: the commit is
    /// taken under the shard's lock and uploaded after it is let go, so
    /// writes and refreshes go on meanwhile. Commits are published in the
    /// order they were taken. The manifest and the highest sequence number
    /// it holds; `None` when nothing was published.
    ///
    /// # Errors
    ///
    /// The engine's or the publish's.
    pub(super) fn publish_shard(
        &self,
        publishing: &Publishing,
        key: &Key,
        index: &str,
        slot: &Arc<Mutex<ShardSlot>>,
        only_if_due: bool,
    ) -> Result<Option<(Published, i64)>, String> {
        if only_if_due {
            // Not due, or the slot is going: no quiesce, no gate.
            if !self.due_now(publishing, key, slot) {
                return Ok(None);
            }
        }
        let _gate = publishing.gate(key, index);
        let (snapshot, term, digest, docs, max_seq_no, logged, shard_key, committer) = {
            // No group of the shard is in flight and none stages until the
            // snapshot is taken, so every write in the commit is in the log.
            let (mut held, _quiet) = super::pipelined::quiet_slot(slot);
            // QUIESCED: no group of the shard is in flight until the snapshot.
            let max_seq_no = held.max_seq_no();
            if held.failed() || held.released() || only_if_due && !publishing.due(key, max_seq_no) {
                return Ok(None);
            }
            if held.sealed() {
                // A sealed slot's commit cannot land until a lift: no
                // request is made, and writes it holds stay in the log.
                return if publishing.unpublished(key, max_seq_no) {
                    // ALLOC: error path; one message.
                    Err(format!("[{index}][{}] is sealed for a move", key.1))
                } else {
                    Ok(None)
                };
            }
            // What the log holds of this shard now is in the commit the
            // snapshot takes.
            let committer = Arc::clone(self.committer_for(&held)?);
            let logged = committer
                .last_position(held.key())
                .map(|at| (held.key().clone(), at));
            let (snapshot, term, digest, docs) = held.snapshot()?;
            (
                snapshot,
                term,
                digest,
                docs,
                max_seq_no,
                logged,
                held.key().clone(),
                committer,
            )
        };
        let (mut lost, mut sealed) = (false, false);
        let done = publishing.with_publisher(key, index, |publisher, node, now| {
            publisher.set_digest(digest);
            publisher.set_docs(docs);
            let done = if only_if_due {
                publisher.publish_routine(&snapshot, snapshot.names(), term, node, -1, now)
            } else {
                publisher.publish(&snapshot, snapshot.names(), term, node, -1, now)
            };
            lost = done.is_err() && publisher.adoption_lost();
            sealed = matches!(
                &done,
                Err(PublishError::Bucket(
                    oss_writer::bucket::BucketError::Sealed { .. }
                ))
            );
            Ok((done.map_err(|e| e.to_string())?, publisher.staged_age()))
        });
        let (done, age) = match done {
            Ok(done) => done,
            Err(reason) => {
                if lost {
                    self.release_lost(key, slot);
                }
                if sealed {
                    // A seal landed in the bucket's manifest after this
                    // process opened the member: it takes no write after.
                    lock(slot).set_sealed(true);
                }
                return Err(reason);
            }
        };
        if done.staged {
            // The register does not hold it: the shard still counts as
            // unpublished, and the log is trimmed when a register write
            // lands. The lazy policy's due clock moves on, or the shard
            // would be due at every pass.
            let covered = logged.as_ref().map(|(_, at)| *at);
            publishing.stage_pending(key, logged, max_seq_no);
            if !committer.is_quorum() {
                // Commit records are S3 log hints; the quorum log carries none.
                self.log_staged(&shard_key, term, age, covered, &done.manifest, max_seq_no);
            }
            publishing.published(key, max_seq_no);
            return Ok(Some((done, max_seq_no)));
        }
        publishing.published(key, max_seq_no);
        if !committer.is_quorum() {
            self.log_checkpointed(key, max_seq_no);
        }
        if let Some((shard, at)) = publishing.take_pending(key, logged).0 {
            // The log no longer needs these records: its lease stops naming
            // epochs that hold nothing else, and a successor has less to take.
            committer.on_published(&shard, at);
        }
        Ok(Some((done, max_seq_no)))
    }

    /// Lets go of a handed-over shard whose register moved before its first
    /// publish: its publisher will not write over the newer commit, so the
    /// shard is released (by the last group in flight, when one is) and the
    /// next write reopens it from its head, as any shard not held is.
    pub(super) fn release_lost(&self, key: &Key, slot: &Arc<Mutex<ShardSlot>>) {
        let mut held = lock(slot);
        let pipe = held.pipeline();
        pipe.fail();
        let idle = !pipe.busy();
        if idle {
            held.release();
        }
        drop(held);
        if idle {
            self.release(&key.0, key.1, slot);
        }
    }

    /// Lets go of every shard this node holds, because its lease was revoked:
    /// a peer judged it dead and may hold the shards by now. Each is
    /// released as a lost shard is (by the last group in flight, when one
    /// is), so no read or write is served from an engine the new owner
    /// has moved past. The log is durable: the next request reopens a shard
    /// from its head, or is sent to the node that holds it. Returns how many
    /// shards were held.
    pub fn release_all(&self) -> usize {
        // ALLOC: one handle a held shard, once a revocation.
        let held: Vec<(Key, Arc<Mutex<ShardSlot>>)> = lock(&self.shards)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        for (key, slot) in &held {
            self.release_lost(key, slot);
        }
        held.len()
    }

    /// Writes the register for every shard whose staged commit has reached
    /// its checkpoint age, with no snapshot and no upload, `flush_threads`
    /// at once. A shard whose staged commit was dropped is published in full
    /// instead; one whose copies fell short keeps its staged commit for the
    /// next pass.
    pub(super) fn checkpoint_staged(&self, publishing: &Publishing) -> Vec<String> {
        let keys = publishing.staged_keys();
        super::bounded::run_bounded(&keys, publishing.flush_threads(), |key| {
            self.checkpoint_one(publishing, key, false).err()
        })
        .into_iter()
        .flatten()
        // ALLOC: error path; one message a failed shard.
        .collect()
    }

    /// [`Self::checkpoint_staged`] for one shard: how its register was
    /// written, or its failure. With `force` the staged commit is written
    /// whatever its age, and a shard still counted as staged whose
    /// publisher no longer holds a staged commit is published in full.
    pub(super) fn checkpoint_one(
        &self,
        publishing: &Publishing,
        key: &Key,
        force: bool,
    ) -> Result<Wrote, String> {
        let Some(index) = self.names.name_of(&key.0) else {
            // The index is gone: nothing to write. The log stays untrimmed.
            publishing.take_pending(key, None);
            return Ok(Wrote::Nothing);
        };
        // What was staged is taken under the gate that flushed it: a
        // publish staging a newer commit afterwards keeps its own entry.
        let (written, taken, still_counted) = {
            let _gate = publishing.gate(key, &index);
            let written = publishing.with_publisher(key, &index, |publisher, _, _| {
                Ok(if force {
                    publisher.flush_staged()
                } else {
                    publisher.flush_due()
                })
            });
            let taken =
                matches!(written, Ok(Ok(Some(_)))).then(|| publishing.take_pending(key, None));
            let still_counted = publishing.staged_through(key).is_some();
            (written, taken, still_counted)
        };
        if let Some((logged, through)) = taken {
            let committer = self.committer_of_key(key);
            if committer.as_ref().is_some_and(|c| !c.is_quorum()) {
                self.log_checkpointed(key, through);
            }
            if let Some(((shard, at), committer)) = logged.zip(committer) {
                committer.on_published(&shard, at);
            }
            if let Some(t) = self.tail.get() {
                t.published(&key.0, key.1, through);
            }
            return Ok(Wrote::Flushed);
        }
        match written {
            // Asked to write it now, and the publisher dropped what was
            // staged (an expired pack) while the shard still counts it: only
            // a full publish holds those writes.
            Ok(Ok(None)) if force && still_counted => {}
            Ok(Ok(_)) => return Ok(Wrote::Nothing),
            // The staged commit waits for its copies: a full publish now
            // would ask the same holders again.
            Ok(Err(PublishError::CopiesShort)) => {
                // ALLOC: error path; one message a short shard.
                return Err(format!(
                    "[{}][{}] {}",
                    key.0,
                    key.1,
                    PublishError::CopiesShort
                ));
            }
            _ => {}
        }
        let Some(slot) = self.slot(&key.0, key.1) else {
            publishing.take_pending(key, None);
            return Ok(Wrote::Nothing);
        };
        // Copies short or backing off: the publish would be refused after
        // quiescing the shard and taking a snapshot.
        if !publishing.copies_ready(key, &index) {
            // ALLOC: error path; one message a short shard.
            return Err(format!(
                "[{}][{}] {}",
                key.0,
                key.1,
                PublishError::CopiesShort
            ));
        }
        self.publish_in_full(publishing, key, &index, &slot)
    }

    /// Publishes `slot` in full, now: an upload and a register write. The
    /// tail lets go of what the commit holds.
    pub(super) fn publish_in_full(
        &self,
        publishing: &Publishing,
        key: &Key,
        index: &str,
        slot: &Arc<Mutex<ShardSlot>>,
    ) -> Result<Wrote, String> {
        match self.publish_shard(publishing, key, index, slot, false) {
            Ok(Some((done, max_seq_no))) => {
                self.staged(&key.0, key.1, &done.manifest);
                self.offer_split(index, &key.0, key.1, &done.manifest);
                if let Some(t) = self.tail.get() {
                    t.published(&key.0, key.1, max_seq_no);
                }
                Ok(Wrote::Published)
            }
            Ok(None) => Ok(Wrote::Nothing),
            // ALLOC: error path; one message a failed shard.
            Err(reason) => Err(format!("[{}][{}] {reason}", key.0, key.1)),
        }
    }
}

/// How a pass wrote a shard's register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wrote {
    /// Not at all: nothing was due, or the shard is gone.
    Nothing,
    /// Its staged commit, with no upload.
    Flushed,
    /// A full publish: an upload and a register write.
    Published,
}
